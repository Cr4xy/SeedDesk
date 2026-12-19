//! Changing how much processor time one of the desktop user's processes gets.
//!
//! Any process may make itself, or another process of its own user, *less*
//! favoured. Making one *more* favoured than its user's `RLIMIT_NICE` allows
//! takes `CAP_SYS_NICE`, and a desktop login's limit is zero, so no
//! application of the desktop can raise a priority on its own. The fixed
//! host service holds that capability; the stable broker adapts requests through an
//! endpoint only the desktop user can reach: give one named process of that
//! user a niceness from [`HIGHEST_PRIORITY_NICE`] to [`LOWEST_PRIORITY_NICE`].
//! What "high priority" means, and which process deserves it, is the asking
//! application's policy, never the broker's.
//!
//! Every SeedDesk launch shares its login's one CPU group, so a niceness
//! changed here decides how that program shares the processor with the rest
//! of the desktop's programs, while the groups around the login still divide
//! the machine between it, the system services and background work.
//!
//! A request names its process by PID and kernel start time, so a PID handed
//! out again after the chosen process ended is refused rather than changed.
//! The broker pins the process with a pidfd before it reads that identity, and
//! confirms through the same pidfd after the change that the process it read
//! is still the one the PID names. Niceness belongs to each thread on Linux,
//! so every thread of the process is changed, and a thread started afterwards
//! inherits the value from the thread that starts it.
//!
//! SeedDesk's background work keeps its own scheduling: its processes are
//! refused, because the Test Worker Pool's promise that the desktop comes
//! first is made by that group and must not be undone one process at a time.

use std::{
    fs,
    io::{self, Read, Write},
    os::{
        fd::{FromRawFd, OwnedFd},
        unix::{io::AsRawFd, net::UnixStream},
    },
    path::Path,
    time::Duration,
};

use crate::{process_facts, system::BACKGROUND_WORK_SERVICE_NAME};

pub const PROCESS_PRIORITY_SOCKET_ENV: &str = "SEEDDESK_PROCESS_PRIORITY_SOCKET";
pub const PROCESS_PRIORITY_SOCKET_PATH: &str = crate::locations::PROCESS_PRIORITY_SOCKET_PATH;
pub const PROCESS_PRIORITY_SOCKET_NAME: &str = "process-priority";

/// Capped at -10 (~9x CPU share) rather than -20 (~86x) so other desktop apps still progress.
pub const HIGHEST_PRIORITY_NICE: i32 = -10;
pub const LOWEST_PRIORITY_NICE: i32 = 19;

/// How long the broker waits for a connected client to send its request.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(1);

/// The request's fixed length: magic, PID, start ticks and niceness.
pub const REQUEST_BYTES: usize = 20;
const REQUEST_MAGIC: [u8; 4] = *b"SDP1";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PriorityRequest {
    pub pid: u32,
    /// The process's start time in clock ticks since boot, field 22 of
    /// `/proc/<pid>/stat`.
    pub start_ticks: u64,
    pub nice: i32,
}

impl PriorityRequest {
    /// The request as it is written to the endpoint: the magic, then the PID,
    /// the start ticks and the niceness, each little-endian.
    #[must_use]
    pub fn encode(self) -> [u8; REQUEST_BYTES] {
        let mut bytes = [0; REQUEST_BYTES];
        bytes[..4].copy_from_slice(&REQUEST_MAGIC);
        bytes[4..8].copy_from_slice(&self.pid.to_le_bytes());
        bytes[8..16].copy_from_slice(&self.start_ticks.to_le_bytes());
        bytes[16..].copy_from_slice(&self.nice.to_le_bytes());
        bytes
    }

    /// Decode a request the broker may act on, or `None`.
    /// Refuses PIDs `0` (names no process) and `1` (machine's first process belongs to no desktop
    /// user).
    #[must_use]
    pub fn decode(bytes: &[u8; REQUEST_BYTES]) -> Option<Self> {
        if bytes[..4] != REQUEST_MAGIC {
            return None;
        }
        let pid = u32::from_le_bytes(bytes[4..8].try_into().ok()?);
        let start_ticks = u64::from_le_bytes(bytes[8..16].try_into().ok()?);
        let nice = i32::from_le_bytes(bytes[16..].try_into().ok()?);
        let request = Self {
            pid,
            start_ticks,
            nice,
        };
        (pid > 1
            && i32::try_from(pid).is_ok()
            && (HIGHEST_PRIORITY_NICE..=LOWEST_PRIORITY_NICE).contains(&nice))
        .then_some(request)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum PriorityOutcome {
    /// Every thread of the process now has the requested niceness.
    Applied = 1,
    /// No process with that PID and start time is running.
    Gone = 2,
    /// The process runs as another user, the machine's own services included.
    NotYours = 3,
    /// The process is SeedDesk's background work, whose scheduling stays the
    /// group's.
    BackgroundWork = 4,
    /// The request was incomplete, or asked for a niceness out of range.
    Malformed = 5,
    Failed = 6,
}

impl PriorityOutcome {
    #[must_use]
    pub const fn byte(self) -> u8 {
        self as u8
    }

    #[must_use]
    pub const fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            1 => Some(Self::Applied),
            2 => Some(Self::Gone),
            3 => Some(Self::NotYours),
            4 => Some(Self::BackgroundWork),
            5 => Some(Self::Malformed),
            6 => Some(Self::Failed),
            _ => None,
        }
    }
}

pub fn read_request(stream: &mut UnixStream) -> Option<PriorityRequest> {
    PriorityRequest::decode(&read_request_bytes(stream)?)
}

/// Read bytes for either request type served on this endpoint (priority or
/// `crate::dedicated_cores`, which share `REQUEST_BYTES`).
/// Returns `None` if the client sends too little before timeout.
pub fn read_request_bytes(stream: &mut UnixStream) -> Option<[u8; REQUEST_BYTES]> {
    let mut bytes = [0; REQUEST_BYTES];
    stream.set_read_timeout(Some(REQUEST_TIMEOUT)).ok()?;
    stream.read_exact(&mut bytes).ok()?;
    Some(bytes)
}

/// Carry out one request for a client that runs as `session_uid`, which the
/// caller has established from the kernel's peer credentials. `proc_root` is
/// `/proc` everywhere but in tests.
#[must_use]
pub fn carry_out(request: PriorityRequest, session_uid: u32, proc_root: &Path) -> PriorityOutcome {
    let pidfd = match pin(request.pid, request.start_ticks, session_uid, proc_root) {
        Ok(pidfd) => pidfd,
        Err(outcome) => return outcome,
    };
    crate::privileged_service::priority(&pidfd, request.start_ticks, request.nice)
        .unwrap_or(PriorityOutcome::Failed)
}

pub fn answer(stream: &mut UnixStream, outcome: PriorityOutcome) -> io::Result<()> {
    stream.write_all(&[outcome.byte()])
}

#[cfg(test)]
fn apply(
    request: PriorityRequest,
    session_uid: u32,
    proc_root: &Path,
    mut set: impl FnMut(u32, i32) -> io::Result<()>,
) -> PriorityOutcome {
    let pidfd = match pin(request.pid, request.start_ticks, session_uid, proc_root) {
        Ok(pidfd) => pidfd,
        Err(outcome) => return outcome,
    };
    let process = proc_root.join(request.pid.to_string());
    // Twice, because a thread started during the first pass by a thread the
    // pass had not reached yet inherited the old value.
    for _ in 0..2 {
        if change_every_thread(&process.join("task"), request.nice, &mut set).is_err() {
            return PriorityOutcome::Failed;
        }
    }
    if process_lives(&pidfd) {
        PriorityOutcome::Applied
    } else {
        PriorityOutcome::Gone
    }
}

/// Pins pid via pidfd and validates ownership/cgroup; callers must recheck process_lives after
/// numeric ops since reaping frees the PID.
pub fn pin(
    pid: u32,
    start_ticks: u64,
    session_uid: u32,
    proc_root: &Path,
) -> Result<OwnedFd, PriorityOutcome> {
    // Pinned first: while this descriptor says the process lives, its PID
    // cannot have been handed to anything else, so what is read below is
    // about the process the request named.
    let pidfd = match open_pidfd(pid) {
        Ok(pidfd) => pidfd,
        Err(error) if error.raw_os_error() == Some(libc::ESRCH) => {
            return Err(PriorityOutcome::Gone)
        }
        Err(_) => return Err(PriorityOutcome::Failed),
    };
    let process = proc_root.join(pid.to_string());
    match process_facts::reference(&process, pid) {
        Ok(Some(found)) if found.start_ticks == start_ticks => {}
        Ok(_) => return Err(PriorityOutcome::Gone),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(PriorityOutcome::Gone),
        Err(_) => return Err(PriorityOutcome::Failed),
    }
    match process_facts::belongs_to_user(&process, session_uid) {
        Ok(true) => {}
        Ok(false) => return Err(PriorityOutcome::NotYours),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(PriorityOutcome::Gone),
        Err(_) => return Err(PriorityOutcome::Failed),
    }
    match fs::read_to_string(process.join("cgroup")) {
        Ok(membership) if is_background_work(&membership) => Err(PriorityOutcome::BackgroundWork),
        Ok(_) => Ok(pidfd),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Err(PriorityOutcome::Gone),
        Err(_) => Err(PriorityOutcome::Failed),
    }
}

/// Whether a `/proc/<pid>/cgroup` document places the process in SeedDesk's
/// background-work group or below it.
fn is_background_work(membership: &str) -> bool {
    let group = format!("/{BACKGROUND_WORK_SERVICE_NAME}");
    membership
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .map(str::trim)
        .is_some_and(|path| {
            path == group
                || path
                    .strip_prefix(group.as_str())
                    .is_some_and(|below| below.starts_with('/'))
        })
}

/// Give every thread listed in a process's `task` directory `nice`.
///
/// A thread that ended between the listing and its change is no longer part
/// of the process and is passed over; any other refusal is the answer.
#[cfg(test)]
fn change_every_thread(
    tasks: &Path,
    nice: i32,
    set: &mut impl FnMut(u32, i32) -> io::Result<()>,
) -> io::Result<()> {
    for entry in fs::read_dir(tasks)? {
        let Some(tid) = entry?
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        match set(tid, nice) {
            Ok(()) => {}
            Err(error) if error.raw_os_error() == Some(libc::ESRCH) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(test)]
fn set_thread_nice(tid: u32, nice: i32) -> io::Result<()> {
    // SAFETY: setpriority reads only its integer arguments.
    let result = unsafe { libc::setpriority(libc::PRIO_PROCESS, tid as libc::id_t, nice) };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

pub(crate) fn open_pidfd(pid: u32) -> io::Result<OwnedFd> {
    // SAFETY: pidfd_open reads no caller memory and returns a new descriptor
    // or -1.
    let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    let raw = i32::try_from(raw).map_err(|_| io::Error::other("pidfd out of range"))?;
    // SAFETY: pidfd_open returned this new descriptor, owned by nobody else.
    Ok(unsafe { OwnedFd::from_raw_fd(raw) })
}

#[must_use]
pub fn process_lives(pidfd: &OwnedFd) -> bool {
    // SAFETY: signal zero only checks that the pinned process may be
    // signalled; the null info pointer is what the call documents for it.
    let result = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            pidfd.as_raw_fd(),
            0,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        )
    };
    result == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::RefCell,
        path::PathBuf,
        process::{Child, Command, Stdio},
    };

    /// A short-lived child of the test that is killed and reaped on every
    /// exit path.
    struct Sleeper(Child);

    impl Sleeper {
        fn start() -> Self {
            Self(
                Command::new("sleep")
                    .arg("infinity")
                    .stdin(Stdio::null())
                    .spawn()
                    .expect("start a process to change"),
            )
        }

        fn pid(&self) -> u32 {
            self.0.id()
        }

        fn start_ticks(&self) -> u64 {
            process_facts::reference(&PathBuf::from(format!("/proc/{}", self.pid())), self.pid())
                .expect("read the child's start time")
                .expect("the child is running")
                .start_ticks
        }

        fn nice(&self) -> i32 {
            let stat = fs::read_to_string(format!("/proc/{}/stat", self.pid()))
                .expect("read the child's scheduling");
            let (_, fields) = stat.rsplit_once(')').expect("a stat line");
            fields
                .split_whitespace()
                .nth(16)
                .and_then(|nice| nice.parse().ok())
                .expect("a niceness")
        }
    }

    impl Drop for Sleeper {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn uid() -> u32 {
        // SAFETY: getuid has no arguments and cannot fail.
        unsafe { libc::getuid() }
    }

    #[test]
    fn a_request_reads_back_exactly_as_it_was_written() {
        let request = PriorityRequest {
            pid: 4242,
            start_ticks: 0x0102_0304_0506_0708,
            nice: HIGHEST_PRIORITY_NICE,
        };
        let bytes = request.encode();
        assert_eq!(&bytes[..4], b"SDP1");
        assert_eq!(PriorityRequest::decode(&bytes), Some(request));
    }

    #[test]
    fn a_request_out_of_range_or_for_no_process_is_refused() {
        let valid = PriorityRequest {
            pid: 4242,
            start_ticks: 7,
            nice: 0,
        };
        for refused in [
            PriorityRequest {
                nice: HIGHEST_PRIORITY_NICE - 1,
                ..valid
            },
            PriorityRequest {
                nice: LOWEST_PRIORITY_NICE + 1,
                ..valid
            },
            PriorityRequest { pid: 0, ..valid },
            PriorityRequest { pid: 1, ..valid },
            PriorityRequest {
                pid: u32::MAX,
                ..valid
            },
        ] {
            assert_eq!(
                PriorityRequest::decode(&refused.encode()),
                None,
                "{refused:?}"
            );
        }
        let mut foreign = valid.encode();
        foreign[3] = b'2';
        assert_eq!(PriorityRequest::decode(&foreign), None);
        for nice in [HIGHEST_PRIORITY_NICE, LOWEST_PRIORITY_NICE] {
            let edge = PriorityRequest { nice, ..valid };
            assert_eq!(PriorityRequest::decode(&edge.encode()), Some(edge));
        }
    }

    #[test]
    fn every_outcome_survives_its_byte_and_nothing_else_is_one() {
        for outcome in [
            PriorityOutcome::Applied,
            PriorityOutcome::Gone,
            PriorityOutcome::NotYours,
            PriorityOutcome::BackgroundWork,
            PriorityOutcome::Malformed,
            PriorityOutcome::Failed,
        ] {
            assert_eq!(PriorityOutcome::from_byte(outcome.byte()), Some(outcome));
        }
        assert_eq!(PriorityOutcome::from_byte(0), None);
        assert_eq!(PriorityOutcome::from_byte(7), None);
    }

    #[test]
    fn background_work_is_recognised_by_its_unified_group_alone() {
        for member in [
            "0::/seeddesk-background-work.service\n",
            "0::/seeddesk-background-work.service/work\n",
            "1:name=systemd:/x\n0::/seeddesk-background-work.service/job-3\n",
        ] {
            assert!(is_background_work(member), "{member:?}");
        }
        for outsider in [
            "0::/user.slice/user-1000.slice/session-2.scope/seeddesk-applications/launch-4\n",
            "0::/seeddesk-background-work.service-other\n",
            "2:cpu:/seeddesk-background-work.service\n",
            "",
        ] {
            assert!(!is_background_work(outsider), "{outsider:?}");
        }
    }

    fn fake_tasks(tids: &[u32]) -> tempfile::TempDir {
        let root = tempfile::tempdir().expect("a task directory");
        for tid in tids {
            fs::create_dir(root.path().join(tid.to_string())).expect("a task");
        }
        fs::create_dir(root.path().join("not-a-thread")).expect("a stray entry");
        root
    }

    #[test]
    fn every_thread_is_changed_and_one_that_ended_meanwhile_is_passed_over() {
        let tasks = fake_tasks(&[100, 101, 102]);
        let changed = RefCell::new(Vec::new());
        change_every_thread(tasks.path(), -10, &mut |tid, nice| {
            changed.borrow_mut().push((tid, nice));
            if tid == 101 {
                Err(io::Error::from_raw_os_error(libc::ESRCH))
            } else {
                Ok(())
            }
        })
        .expect("an ended thread is not a refusal");
        let mut changed = changed.into_inner();
        changed.sort_unstable();
        assert_eq!(changed, [(100, -10), (101, -10), (102, -10)]);
    }

    #[test]
    fn a_thread_the_machine_refuses_is_the_answer() {
        let tasks = fake_tasks(&[100]);
        let refused = change_every_thread(tasks.path(), -10, &mut |_, _| {
            Err(io::Error::from_raw_os_error(libc::EPERM))
        })
        .expect_err("a refusal is reported");
        assert_eq!(refused.raw_os_error(), Some(libc::EPERM));
    }

    /// Tests real kernel calls on a child's real threads: gate tests run in SeedDesk's
    /// background-work group at their own niceness, which the child inherits.
    /// Fakes a desktop-program cgroup record and sets least-favoured niceness (unprivileged from
    /// any starting nice; more-favoured takes the same path with broker privilege).
    #[test]
    fn the_users_own_process_is_given_the_niceness_it_asked_for() {
        let child = Sleeper::start();
        let root = fake_process(&child, uid(), DESKTOP_PROGRAM);
        let request = PriorityRequest {
            pid: child.pid(),
            start_ticks: child.start_ticks(),
            nice: LOWEST_PRIORITY_NICE,
        };
        assert_eq!(
            apply(request, uid(), root.path(), set_thread_nice),
            PriorityOutcome::Applied
        );
        assert_eq!(child.nice(), LOWEST_PRIORITY_NICE);
    }

    #[test]
    fn a_pid_handed_out_again_is_not_the_process_that_was_chosen() {
        let child = Sleeper::start();
        let before = child.nice();
        let root = fake_process(&child, uid(), DESKTOP_PROGRAM);
        let request = PriorityRequest {
            pid: child.pid(),
            start_ticks: child.start_ticks() + 1,
            nice: LOWEST_PRIORITY_NICE,
        };
        let set = |_: u32, _: i32| -> io::Result<()> { panic!("nothing is changed") };
        assert_eq!(
            apply(request, uid(), root.path(), set),
            PriorityOutcome::Gone
        );
        assert_eq!(child.nice(), before);
    }

    #[test]
    fn a_process_that_has_ended_is_gone() {
        let mut child = Sleeper::start();
        let request = PriorityRequest {
            pid: child.pid(),
            start_ticks: child.start_ticks(),
            nice: 7,
        };
        child.0.kill().expect("end the child");
        child.0.wait().expect("reap the child");
        let set = |_: u32, _: i32| -> io::Result<()> { panic!("nothing is changed") };
        assert_eq!(
            apply(request, uid(), Path::new("/proc"), set),
            PriorityOutcome::Gone
        );
    }

    const DESKTOP_PROGRAM: &str =
        "0::/user.slice/user-1000.slice/session-2.scope/seeddesk-applications/launch-4\n";

    /// Builds a fake `/proc` record for `child` (`uid` and `cgroup`) while pinning the real process
    /// via pidfd and using its real threads.
    fn fake_process(child: &Sleeper, uid: u32, cgroup: &str) -> tempfile::TempDir {
        let root = tempfile::tempdir().expect("a process root");
        let process = root.path().join(child.pid().to_string());
        fs::create_dir(&process).expect("a process record");
        std::os::unix::fs::symlink(format!("/proc/{}/task", child.pid()), process.join("task"))
            .expect("the child's threads");
        seeddesk_atomic_file::write(
            process.join("stat"),
            format!(
                "{} (sleep) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 {} 0 0\n",
                child.pid(),
                child.start_ticks()
            ),
        )
        .expect("a stat record");
        seeddesk_atomic_file::write(
            process.join("status"),
            format!("Name:\tsleep\nUid:\t{uid}\t{uid}\t{uid}\t{uid}\n"),
        )
        .expect("a status record");
        seeddesk_atomic_file::write(process.join("cgroup"), cgroup).expect("a cgroup record");
        root
    }

    #[test]
    fn another_users_process_is_not_the_desktop_users_to_change() {
        let child = Sleeper::start();
        let root = fake_process(&child, uid() + 1, "0::/system.slice/x.service\n");
        let request = PriorityRequest {
            pid: child.pid(),
            start_ticks: child.start_ticks(),
            nice: HIGHEST_PRIORITY_NICE,
        };
        let set = |_: u32, _: i32| -> io::Result<()> { panic!("nothing is changed") };
        assert_eq!(
            apply(request, uid(), root.path(), set),
            PriorityOutcome::NotYours
        );
    }

    #[test]
    fn background_work_keeps_the_scheduling_of_its_group() {
        let child = Sleeper::start();
        let root = fake_process(
            &child,
            uid(),
            "0::/seeddesk-background-work.service/job-1\n",
        );
        let request = PriorityRequest {
            pid: child.pid(),
            start_ticks: child.start_ticks(),
            nice: HIGHEST_PRIORITY_NICE,
        };
        let set = |_: u32, _: i32| -> io::Result<()> { panic!("nothing is changed") };
        assert_eq!(
            apply(request, uid(), root.path(), set),
            PriorityOutcome::BackgroundWork
        );
    }

    #[test]
    fn a_more_favoured_niceness_the_kernel_refuses_is_reported_as_refused() {
        let child = Sleeper::start();
        let before = child.nice();
        let root = fake_process(&child, uid(), DESKTOP_PROGRAM);
        let request = PriorityRequest {
            pid: child.pid(),
            start_ticks: child.start_ticks(),
            nice: HIGHEST_PRIORITY_NICE,
        };
        let changed = RefCell::new(Vec::new());
        let set = |tid: u32, nice: i32| {
            changed.borrow_mut().push((tid, nice));
            Err(io::Error::from_raw_os_error(libc::EACCES))
        };
        assert_eq!(
            apply(request, uid(), root.path(), set),
            PriorityOutcome::Failed
        );
        assert_eq!(changed.into_inner(), [(child.pid(), HIGHEST_PRIORITY_NICE)]);
        assert_eq!(child.nice(), before);
    }

    #[test]
    fn a_request_is_read_from_the_connection_and_a_short_one_is_none() {
        let child = Sleeper::start();
        let root = fake_process(&child, uid(), DESKTOP_PROGRAM);
        let (mut client, mut server) = UnixStream::pair().expect("a connection");
        let request = PriorityRequest {
            pid: child.pid(),
            start_ticks: child.start_ticks(),
            nice: LOWEST_PRIORITY_NICE,
        };
        client
            .write_all(&request.encode())
            .expect("send the request");
        let received = read_request(&mut server).expect("a whole request");
        assert_eq!(received, request);
        let outcome = apply(received, uid(), root.path(), set_thread_nice);
        assert_eq!(outcome, PriorityOutcome::Applied);
        answer(&mut server, outcome).expect("answer");
        let mut reply = [0];
        client.read_exact(&mut reply).expect("the answer");
        assert_eq!(
            PriorityOutcome::from_byte(reply[0]),
            Some(PriorityOutcome::Applied)
        );
        assert_eq!(child.nice(), LOWEST_PRIORITY_NICE);

        let (mut client, mut server) = UnixStream::pair().expect("a connection");
        client
            .write_all(&request.encode()[..9])
            .expect("send half a request");
        crate::socket_end::end_socket(&client);
        assert_eq!(read_request(&mut server), None);
    }
}
