//! The broker's own descriptor budget, and the limit its children keep.
//!
//! The broker retains descriptors for every running application: its windows'
//! buffers and sockets, and the custody a private bus registration pins. A
//! login's ordinary soft limit of 1024 is therefore used up by a couple of dozen
//! ordinary windows, and then a new application's registration is refused.
//! A process may raise its soft limit up to the hard limit without any
//! privilege, so the broker raises its own when it starts. Mutter, KWin and Sway
//! raise theirs too, all the way to the hard limit; this one stops at 65536. The
//! render daemon, which holds every window's buffers too, raises its own the
//! same way; it starts no program that would inherit it.
//!
//! The broker holds every launch to an account of these descriptors
//! (`src/compositor/wayland/descriptor_accounts.rs`): its programs' connections
//! and everything they make the broker keep, and all launches together to half
//! the table. The rest is the broker's own. The descriptors libwayland holds
//! inside a connection's own buffers are not counted, so the table can still
//! fill; every listener of the broker therefore survives a full table: on its
//! own thread through `seeddesk_wait::descriptor_limit::AcceptRefusals`, on the
//! event loop through `Runtime::accept_listener_connections`. A thread that
//! waits on a stop descriptor beside its listener lists the stop first.
//!
//! This carries one open risk. Nothing written here uses `select`, but C libraries
//! the broker can load import it (glib, libgcrypt, NVIDIA's EGL), and a broker
//! with enough applications open now holds descriptors numbered past 1023 in
//! ordinary use, where it used to get `EMFILE` and refuse the launch. A library
//! that opens a descriptor late can be given such a number, and an `FD_SET`
//! without a bounds check then writes past the end of its `fd_set`. NVIDIA's EGL
//! imports `select` without glibc's checked `__fdelt_chk`, and its disassembly
//! shows two unchecked inline `FD_SET`s. Its strings tie them to `eglCreateMuxNV`'s
//! monitor thread and to `NvSciIpc`, and this project uses neither, but no call
//! graph proves that nothing else reaches them. glib imports the checked form, and
//! libgcrypt's use is unexamined. Nobody has shown this harmless or shown it to
//! happen; other compositors accept the same risk without addressing it.
//!
//! Programs inherit limits, and the login's limits are the ones a program
//! started here is promised (`docs/agents/reference/ROOTLESS_LAUNCH.md`). Some
//! programs break or slow down with a huge soft limit: `select` cannot watch a
//! descriptor past 1023, and some loop over every possible descriptor to close
//! them. So everything the broker starts gets the login's soft limit back, as
//! the last thing that happens before its exec: the child's table is a copy of
//! the broker's until then, and with the broker past the ordinary limit a lower
//! limit would refuse the child's own descriptor work.

use std::{
    io,
    os::unix::process::CommandExt,
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
};

/// Measured 13 bus apps at 983 fds (~75 each); 65,536 fits 800+ apps while capping kernel fd table
/// growth around 0.5 MiB.
/// Stays well below the ~1M hard limit so fd leaks fail and log in the journal before exhausting
/// machine open files.
pub const BROKER_SOFT_LIMIT: libc::rlim_t = 65_536;

const NOT_RAISED: u64 = u64::MAX;

/// The soft limit to give children, once this process has raised its own.
/// An atomic because a child reads it between fork and exec.
static ORDINARY_SOFT: AtomicU64 = AtomicU64::new(NOT_RAISED);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BrokerLimit {
    /// The soft limit this process was born with, which its children keep.
    pub ordinary: u64,
    pub soft: u64,
    pub hard: u64,
}

fn read_limit() -> io::Result<libc::rlimit> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit fills exactly this structure, and is a plain system
    // call on the way to a child's exec.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(limit)
}

fn write_limit(limit: &libc::rlimit) -> io::Result<()> {
    // SAFETY: setrlimit reads exactly this structure, and is a plain system
    // call on the way to a child's exec.
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, limit) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn broker_soft(soft: libc::rlim_t, hard: libc::rlim_t) -> libc::rlim_t {
    soft.max(BROKER_SOFT_LIMIT.min(hard))
}

/// Raise this process's soft limit for a broker's work. Call it once, first
/// thing: only what starts afterwards is spawned with the restoration.
pub fn raise_for_broker() -> io::Result<BrokerLimit> {
    let mut limit = read_limit()?;
    let ordinary = limit.rlim_cur;
    let soft = broker_soft(limit.rlim_cur, limit.rlim_max);
    if soft != ordinary {
        // First, so no child can start from the raised limit unrestored.
        ORDINARY_SOFT.store(ordinary, Ordering::SeqCst);
        limit.rlim_cur = soft;
        if let Err(error) = write_limit(&limit) {
            ORDINARY_SOFT.store(NOT_RAISED, Ordering::SeqCst);
            return Err(error);
        }
    }
    Ok(BrokerLimit {
        ordinary,
        soft,
        hard: limit.rlim_max,
    })
}

/// Give this process the soft limit it was born with, if it raised it. Only
/// plain system calls and an atomic load, so a child may call this between fork
/// and exec; do it last there. See the module comment.
pub fn restore_ordinary() -> io::Result<()> {
    let ordinary = ORDINARY_SOFT.load(Ordering::SeqCst);
    if ordinary == NOT_RAISED {
        return Ok(());
    }
    let mut limit = read_limit()?;
    // Someone may have lowered the hard limit since; a soft limit above it
    // would be refused.
    limit.rlim_cur = ordinary.min(limit.rlim_max);
    write_limit(&limit)
}

/// Must be registered after all other pre_exec hooks so child FD setup completes before lowering
/// the limit.
pub fn for_child(command: &mut Command) -> &mut Command {
    // Skip pre_exec when unraised to preserve std's posix_spawn fast path.
    if ORDINARY_SOFT.load(Ordering::SeqCst) != NOT_RAISED {
        // SAFETY: restore_ordinary is async-signal-safe and allocates nothing.
        unsafe {
            command.pre_exec(restore_ordinary);
        }
    }
    command
}

pub use seeddesk_wait::descriptor_limit::is_exhaustion;

/// Runs [`seeddesk_wait::descriptor_limit::AcceptRefusals::accept`] on a dedicated listener thread,
/// logging the thread name once when refusals begin and once when serving resumes, never per retry.
pub fn accept_for_listener<T>(
    refusals: &mut seeddesk_wait::descriptor_limit::AcceptRefusals,
    accept: impl FnMut() -> io::Result<T>,
    stop: Option<std::os::fd::BorrowedFd<'_>>,
) -> seeddesk_wait::descriptor_limit::Accepted<T> {
    use seeddesk_wait::descriptor_limit::Accepted;
    let accepted = refusals.accept(accept, stop);
    #[cfg(test)]
    if matches!(accepted, Accepted::Paused { .. }) {
        listener_pauses::paused();
    }
    match &accepted {
        Accepted::Paused { first: true } => tracing::warn!(
            event = "broker_listener_descriptors_exhausted",
            listener = std::thread::current().name().unwrap_or("unnamed"),
            "a listener pauses: no descriptor is free for a new connection"
        ),
        Accepted::Connection {
            recovered: true, ..
        } => tracing::info!(
            event = "broker_listener_descriptors_available",
            listener = std::thread::current().name().unwrap_or("unnamed"),
            "a listener takes connections again"
        ),
        _ => {}
    }
    accepted
}

/// The pauses of this crate's listeners, for a test that waits for one before
/// it frees the descriptor table.
#[cfg(test)]
pub(crate) mod listener_pauses {
    static PAUSES: seeddesk_wait::Shared<usize> = seeddesk_wait::Shared::new(0);

    pub(super) fn paused() {
        PAUSES.update(|pauses| *pauses += 1);
    }

    pub(crate) fn await_pause(bound: &impl seeddesk_wait::Bound) -> bool {
        PAUSES.wait_until(bound, |pauses| *pauses > 0).is_some()
    }
}

/// Whether this process could not open one more descriptor right now. Much of
/// the kernel's refusal is lost behind `Option`s on its way to a report, so a
/// report that a step failed asks this as well.
#[must_use]
pub fn exhausted_now() -> bool {
    std::fs::File::open("/dev/null").is_err_and(|error| is_exhaustion(&error))
}

/// This process's soft limit and how many descriptors it holds, for a
/// diagnostic. The count is unknown when it cannot open the listing, which
/// takes a descriptor of its own.
#[must_use]
pub fn usage() -> (Option<u64>, Option<usize>) {
    let soft = read_limit().ok().map(|limit| limit.rlim_cur);
    let open = std::fs::read_dir("/proc/self/fd")
        .ok()
        .map(|entries| entries.count());
    (soft, open)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spawner::{ChildCommand, ChildValue, Program, Slot};
    use std::{
        fs::File,
        os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd},
        process::Stdio,
    };

    /// Each test has a process of its own, so setting this is its own affair.
    fn start_from_login_limit(ordinary: libc::rlim_t) -> libc::rlim_t {
        let mut limit = read_limit().unwrap();
        limit.rlim_cur = ordinary;
        write_limit(&limit).unwrap();
        limit.rlim_max
    }

    fn soft_limit_reported(output: &[u8]) -> u64 {
        std::str::from_utf8(output)
            .unwrap()
            .trim()
            .parse()
            .unwrap_or_else(|error| panic!("{output:?} is no limit: {error}"))
    }

    /// Fill every number up to `past`, so this process stands as a broker does
    /// when it has gone well beyond the ordinary limit: no number below is free.
    fn fill_descriptors_past(past: i32) -> Vec<OwnedFd> {
        let source = File::open("/dev/null").unwrap();
        let mut held = Vec::new();
        loop {
            // SAFETY: fcntl returns one new descriptor, owned here.
            let copy = unsafe { libc::fcntl(source.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
            assert!(copy >= 0, "{}", io::Error::last_os_error());
            // SAFETY: fcntl just returned it, and nothing else owns it.
            held.push(unsafe { OwnedFd::from_raw_fd(copy) });
            if copy > past {
                return held;
            }
        }
    }

    #[test]
    fn the_broker_target_keeps_a_higher_login_limit_and_never_passes_the_hard_limit() {
        assert_eq!(broker_soft(1024, 1_048_576), BROKER_SOFT_LIMIT);
        assert_eq!(broker_soft(1024, 4096), 4096);
        assert_eq!(broker_soft(1024, 1024), 1024);
        assert_eq!(broker_soft(100_000, 1_048_576), 100_000);
        assert_eq!(
            broker_soft(1024, libc::RLIM_INFINITY),
            BROKER_SOFT_LIMIT,
            "an unlimited hard limit asks no more of the broker"
        );
        assert_eq!(
            broker_soft(libc::RLIM_INFINITY, libc::RLIM_INFINITY),
            libc::RLIM_INFINITY
        );
    }

    #[test]
    fn a_process_that_cannot_raise_keeps_its_limit_and_has_nothing_to_restore() {
        write_limit(&libc::rlimit {
            rlim_cur: 512,
            rlim_max: 512,
        })
        .unwrap();
        let raised = raise_for_broker().unwrap();
        assert_eq!(
            raised,
            BrokerLimit {
                ordinary: 512,
                soft: 512,
                hard: 512
            }
        );
        assert_eq!(ORDINARY_SOFT.load(Ordering::SeqCst), NOT_RAISED);
    }

    #[test]
    fn every_child_of_a_raised_broker_keeps_the_login_soft_limit() {
        let hard = start_from_login_limit(1024);
        assert!(
            hard >= 4096,
            "this check needs a hard limit above the ordinary soft limit; it is {hard}"
        );
        let raised = raise_for_broker().unwrap();
        assert_eq!(raised.ordinary, 1024);
        assert_eq!(raised.soft, BROKER_SOFT_LIMIT.min(hard));
        assert_eq!(read_limit().unwrap().rlim_cur, raised.soft);

        // A launch, as the broker makes every program it manages.
        let mut launch = ChildCommand::new(Program::path("/bin/sh"));
        launch.args(["-c", "ulimit -Sn"]);
        let mut prepared = launch.prepare().unwrap();
        prepared.command().stdout(Stdio::piped());
        let output = prepared.output().unwrap();
        assert!(output.status.success());
        assert_eq!(soft_limit_reported(&output.stdout), 1024);

        let mut command = Command::new("/bin/sh");
        command.args(["-c", "ulimit -Sn"]);
        let output = for_child(&mut command).output().unwrap();
        assert!(output.status.success());
        assert_eq!(soft_limit_reported(&output.stdout), 1024);

        let mut command = Command::new("/bin/sh");
        command.args(["-c", "ulimit -Hn"]);
        let output = for_child(&mut command).output().unwrap();
        let reported = std::str::from_utf8(&output.stdout).unwrap().trim();
        if hard != libc::RLIM_INFINITY {
            assert_eq!(reported, hard.to_string());
        }
        assert_eq!(read_limit().unwrap().rlim_cur, raised.soft);
    }

    /// In a forked child with all low fds taken, placing inherited fds at the spawner floor (above
    /// the ordinary limit) must run before restoring the ordinary limit, or dup2 fails.
    #[test]
    fn a_launch_from_a_broker_past_the_ordinary_limit_still_places_its_descriptors() {
        let hard = start_from_login_limit(256);
        assert!(hard >= 4096, "this check needs room; the limit is {hard}");
        // The ordinary limit below the floor makes the order decisive even
        // where the machine's hard limit is low.
        let raised = raise_for_broker().unwrap();
        assert_eq!(raised.ordinary, 256);
        let held = fill_descriptors_past(1200);
        let inherited = File::open("/dev/null").unwrap();
        let kept = File::open("/dev/null").unwrap();
        let mut launch = ChildCommand::new(Program::path("/bin/sh"));
        launch
            .args(["-c", "ulimit -Sn; test -e \"$1\" && echo placed", "sh"])
            .arg(ChildValue::path(Slot::COOPERATION_CONTROL))
            .inherit(inherited.as_fd(), Slot::COOPERATION_CONTROL)
            .keep(kept.as_fd());
        let mut prepared = launch.prepare().unwrap();
        prepared.command().stdout(Stdio::piped());
        let output = prepared.output().unwrap();
        drop(held);
        assert!(
            output.status.success(),
            "{:?}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout), "256\nplaced\n");
    }

    #[test]
    fn exhaustion_is_recognised_for_this_process_and_for_the_machine() {
        assert!(!exhausted_now());
        let (soft, open) = usage();
        assert!(soft.is_some() && open.is_some());

        start_from_login_limit(64);
        let source = File::open("/dev/null").unwrap();
        let mut held = Vec::new();
        loop {
            // SAFETY: fcntl returns one new descriptor, owned here.
            let copy = unsafe { libc::fcntl(source.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
            if copy < 0 {
                assert!(is_exhaustion(&io::Error::last_os_error()));
                break;
            }
            // SAFETY: fcntl just returned it, and nothing else owns it.
            held.push(unsafe { OwnedFd::from_raw_fd(copy) });
        }
        assert!(exhausted_now());
        let (soft, open) = usage();
        assert_eq!(soft, Some(64));
        assert_eq!(open, None, "the listing itself needs a descriptor");
        held.pop();
        assert!(!exhausted_now());
    }
}
