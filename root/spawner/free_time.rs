//! Time the machine was free to run what the console opener waits for: the
//! clock its own waits are judged on. An independent copy of the account
//! supervisor's clock (`src/bin/seeddeskctl/session/free_time.rs`): root and
//! user space share no code.
//!
//! Wall time less, per look, the sum of the waits for a processor, the disk
//! and memory, each the larger of the awaited process's control group's
//! (the `some` totals of its `cpu.pressure`, `io.pressure`,
//! `memory.pressure`) and the machine's (`/proc/pressure`), and of the
//! processor time a guest's host took (`/proc/stat` steal), at most the look:
//! waits that take turns within a look are each real, and the machine's
//! figures show the blocks the group's own accounting does not see (a lock
//! held by a starved peer, a journal commit done by a kernel thread). A login
//! that is slow because the machine is busy never runs out of it; one whose
//! peer hangs on an idle machine does on time, and on a machine whose waits
//! fill every look once that machine leaves it free time again. Without any
//! pressure files every moment counts, as on a clock.
use std::{
    fs, io,
    os::{
        fd::{AsRawFd, RawFd},
        unix::{fs::MetadataExt, net::UnixStream},
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// The kernel's `USER_HZ`, the unit of `/proc/stat`, is 100 on Linux.
const STAT_TICK_MICROS: u64 = 10_000;
const PRESSURE_FILES: [&str; 3] = ["cpu", "io", "memory"];

/// Cumulative busy microseconds: processor, disk and memory pressure of the
/// awaited group and of the machine, each where it exists, then the stolen
/// time of one processor on average.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Busy {
    pub group: Option<[u64; 3]>,
    group_identity: Option<(u64, u64)>,
    pub machine: Option<[u64; 3]>,
    pub steal: u64,
}

impl Busy {
    /// Counters of a group alone: processor, disk, memory, then steal.
    #[cfg(test)]
    pub fn of_group(totals: [u64; 4]) -> Self {
        Self {
            group: Some([totals[0], totals[1], totals[2]]),
            group_identity: None,
            machine: None,
            steal: totals[3],
        }
    }

    /// Busy microseconds from `self` to `after`: for each resource the larger
    /// increase of the two sources both readings have, summed, plus steal.
    /// A different group has unrelated counters: its interval is unknown even
    /// when the machine counters remain comparable, since local stalls may not
    /// appear in the machine's figures.
    fn lost_until(&self, after: &Self) -> Option<u64> {
        if self.group_identity != after.group_identity {
            return None;
        }
        let increase =
            |before: Option<[u64; 3]>, after: Option<[u64; 3]>, index: usize| match (before, after)
            {
                (Some(before), Some(after)) => after[index].saturating_sub(before[index]),
                _ => 0,
            };
        Some(
            (0..3)
                .map(|index| {
                    increase(self.group, after.group, index).max(increase(
                        self.machine,
                        after.machine,
                        index,
                    ))
                })
                .fold(after.steal.saturating_sub(self.steal), u64::saturating_add),
        )
    }
}

/// A wait whose patience is counted in free time.
#[derive(Debug)]
pub struct Patience {
    at: Instant,
    busy: Option<Busy>,
    free: Duration,
    allowed: Duration,
}

impl Patience {
    pub fn start(at: Instant, busy: Option<Busy>, allowed: Duration) -> Self {
        Self {
            at,
            busy,
            free: Duration::ZERO,
            allowed,
        }
    }

    /// Advance to `at`; whether the wait has run out of patience. An
    /// interval's free time is its wall time less its busy time, never below
    /// zero. A group change preserves patience for its unknown interval, then
    /// starts a fresh baseline. Without a reading at either end time counts as free.
    pub fn observe(&mut self, at: Instant, busy: Option<Busy>) -> bool {
        let wall = at.saturating_duration_since(self.at);
        let lost = match (&self.busy, &busy) {
            (Some(before), Some(after)) => before
                .lost_until(after)
                .map(Duration::from_micros)
                .unwrap_or(wall),
            _ => Duration::ZERO,
        };
        self.free += wall.saturating_sub(lost);
        self.at = self.at.max(at);
        self.busy = busy;
        self.exhausted()
    }

    pub fn exhausted(&self) -> bool {
        self.free >= self.allowed
    }

    /// The wall time after which the patience can at the earliest run out.
    pub fn next_look(&self) -> Duration {
        self.allowed.saturating_sub(self.free)
    }
}

/// The reading a wait is judged on: the test clock's, and the busy
/// counters only while the wait is not held, so a move of a held wait counts
/// in full however busy the machine is.
/// One look of a wait: its clock, the busy counters it is judged with, and
/// whether its clock is held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    pub at: Instant,
    pub busy: Option<Busy>,
    pub held: bool,
}

impl From<(Instant, Option<Busy>)> for Look {
    fn from((at, busy): (Instant, Option<Busy>)) -> Self {
        Self {
            at,
            busy,
            held: false,
        }
    }
}

pub fn judged(look: (Instant, bool), busy: impl FnOnce() -> Option<Busy>) -> Look {
    let (at, held) = look;
    Look {
        at,
        busy: if held { None } else { busy() },
        held,
    }
}

/// Receive the complete answer without resetting its free-time budget when
/// only part of the frame arrives. `name` is the wait's name on the test
/// clock.
pub fn receive(
    stream: &mut UnixStream,
    pid: i32,
    name: &'static str,
    allowed: Duration,
    what: &str,
) -> io::Result<super::wire::Packet> {
    let mut incoming = super::wire::Incoming::new();
    await_io(stream, pid, name, allowed, what, |stream| {
        incoming.poll(stream)
    })
}

/// Complete one nonblocking protocol operation within a single free-time
/// budget. A partial read does not restart that budget. EOF is interpreted by
/// the protocol operation, including a successful exec closing its pipe.
///
/// The wait is `name` on the test clock (`held_clock`): held, it is judged on
/// that clock alone, without the busy counters, so a move counts in full; a
/// change to root's clock file is seen at the wait's next look, at most the
/// remaining patience later.
pub fn await_io<T>(
    stream: &mut UnixStream,
    pid: i32,
    name: &'static str,
    allowed: Duration,
    what: &str,
    complete: impl FnMut(&mut UnixStream) -> io::Result<Option<T>>,
) -> io::Result<T> {
    let reader = Reader::of_process(pid);
    let clock = super::held_clock::Wait::start(name);
    let observe = || judged(clock.look(), || reader.read());
    let first = observe();
    await_io_with(
        stream,
        Patience::start(first.at, first.busy, allowed),
        observe,
        |fd, wait| {
            let mut watch = super::sys::PollFd {
                fd,
                events: super::sys::POLLIN,
                revents: 0,
            };
            let wait = wait.as_millis().saturating_add(1).min(i32::MAX as u128) as i32;
            match super::sys::poll_ready(std::slice::from_mut(&mut watch), wait) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => Ok(false),
                Err(error) => Err(error),
                Ok(_) => Ok(watch.revents != 0),
            }
        },
        what,
        complete,
    )
}

/// Wait for a complete answer: `observe` reads the clock and
/// the busy counters, `readable` waits at most the given wall time for `fd`.
pub fn await_answer_with<L: Into<Look>>(
    fd: RawFd,
    mut patience: Patience,
    mut observe: impl FnMut() -> L,
    mut readable: impl FnMut(RawFd, Duration) -> io::Result<bool>,
    what: &str,
) -> io::Result<()> {
    let mut wait = patience.next_look();
    loop {
        if readable(fd, wait)? {
            return Ok(());
        }
        let previous = patience.at;
        let Look { at, busy, held } = observe().into();
        if patience.observe(at, busy) {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("{what} neither answered nor ended while the machine was free for it"),
            ));
        }
        // A held clock that stood since the last look looks again on a real
        // cadence, never a near-spin on what is left; without a hold every
        // look waits what is left, as always.
        wait = if held && at == previous {
            patience.next_look().max(STANDING_LOOK)
        } else {
            patience.next_look()
        };
    }
}

/// How long a wait whose held clock stands still sleeps before it looks
/// again.
const STANDING_LOOK: Duration = Duration::from_secs(1);

/// The protocol operation polls without blocking; readiness alone never
/// proves completion. Both a partial frame and a repeatedly readable peer
/// keep consuming the original patience.
pub(crate) fn await_io_with<T, L: Into<Look>>(
    stream: &mut UnixStream,
    patience: Patience,
    observe: impl FnMut() -> L,
    mut readable: impl FnMut(RawFd, Duration) -> io::Result<bool>,
    what: &str,
    mut complete: impl FnMut(&mut UnixStream) -> io::Result<Option<T>>,
) -> io::Result<T> {
    stream.set_nonblocking(true)?;
    let mut answer = None;
    let result = await_answer_with(
        stream.as_raw_fd(),
        patience,
        observe,
        |fd, wait| {
            answer = complete(stream)?;
            if answer.is_none() && readable(fd, wait)? {
                answer = complete(stream)?;
            }
            Ok(answer.is_some())
        },
        what,
    );
    let restored = stream.set_nonblocking(false);
    result.and_then(|()| restored.map(|()| answer.expect("completed protocol answer")))
}

#[cfg(test)]
fn receive_with(
    stream: &mut UnixStream,
    patience: Patience,
    observe: impl FnMut() -> (Instant, Option<Busy>),
    readable: impl FnMut(RawFd, Duration) -> io::Result<bool>,
    what: &str,
) -> io::Result<super::wire::Packet> {
    let mut incoming = super::wire::Incoming::new();
    await_io_with(stream, patience, observe, readable, what, |stream| {
        incoming.poll(stream)
    })
}

/// Whose control group a [`Reader`] reads.
#[derive(Debug)]
enum Awaited {
    /// The group `pid` runs in, found anew each time (logind moves a
    /// login's first process into its scope while it is awaited).
    Process(i32),
    /// A fixed group below the cgroup root, such as a system service's.
    Group(PathBuf),
}

/// The busy counters of the control group of what a wait awaits, and of
/// the machine.
#[derive(Debug)]
pub struct Reader {
    awaited: Awaited,
    cgroup_root: PathBuf,
    proc_root: PathBuf,
}

impl Reader {
    pub fn of_process(pid: i32) -> Self {
        Self::at(pid, Path::new("/sys/fs/cgroup"), Path::new("/proc"))
    }

    /// The group at `group` below `/sys/fs/cgroup`.
    pub fn of_group(group: &str) -> Self {
        Self::group_at(group, Path::new("/sys/fs/cgroup"), Path::new("/proc"))
    }

    pub fn at(pid: i32, cgroup_root: &Path, proc_root: &Path) -> Self {
        Self {
            awaited: Awaited::Process(pid),
            cgroup_root: cgroup_root.to_owned(),
            proc_root: proc_root.to_owned(),
        }
    }

    pub fn group_at(group: &str, cgroup_root: &Path, proc_root: &Path) -> Self {
        Self {
            awaited: Awaited::Group(PathBuf::from(group)),
            cgroup_root: cgroup_root.to_owned(),
            proc_root: proc_root.to_owned(),
        }
    }

    pub fn read(&self) -> Option<Busy> {
        let group = match &self.awaited {
            Awaited::Process(pid) => {
                fs::read_to_string(self.proc_root.join(format!("{pid}/cgroup")))
                    .ok()
                    .and_then(|text| {
                        text.lines()
                            .find_map(|line| line.strip_prefix("0::/"))
                            .map(|path| self.cgroup_root.join(path))
                    })
            }
            Awaited::Group(group) => Some(self.cgroup_root.join(group)),
        };
        busy_of(group.as_deref(), &self.proc_root)
    }
}

/// The counters of `group` (where it has pressure files) and of the machine
/// below `proc_root`; none where neither reports pressure.
fn busy_of(group: Option<&Path>, proc_root: &Path) -> Option<Busy> {
    let (group, group_identity) = group
        .and_then(|group| {
            // Keep this directory open while reading all its counters: a group
            // replaced at the same path must not mix two identities in one sample.
            let directory = fs::File::open(group).ok()?;
            let metadata = directory.metadata().ok()?;
            // descriptor-path: in-process read counters from the directory held by this sample.
            let pinned = PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd()));
            let totals = pressure_in(&pinned, ".pressure")?;
            Some((Some(totals), Some((metadata.dev(), metadata.ino()))))
        })
        .unwrap_or((None, None));
    let machine = pressure_in(&proc_root.join("pressure"), "");
    if group.is_none() && machine.is_none() {
        return None;
    }
    let steal = fs::read_to_string(proc_root.join("stat"))
        .ok()
        .and_then(|text| steal_per_processor(&text))
        .unwrap_or(0);
    Some(Busy {
        group,
        group_identity,
        machine,
        steal,
    })
}

fn pressure_in(directory: &Path, suffix: &str) -> Option<[u64; 3]> {
    let mut totals = [0; 3];
    for (total, name) in totals.iter_mut().zip(PRESSURE_FILES) {
        *total = some_total(&fs::read_to_string(directory.join(format!("{name}{suffix}"))).ok()?)?;
    }
    Some(totals)
}

fn some_total(text: &str) -> Option<u64> {
    text.lines()
        .find_map(|line| line.strip_prefix("some "))?
        .split_whitespace()
        .find_map(|field| field.strip_prefix("total="))?
        .parse()
        .ok()
}

fn steal_per_processor(stat: &str) -> Option<u64> {
    let mut lines = stat.lines();
    let steal: u64 = lines
        .next()?
        .strip_prefix("cpu ")?
        .split_whitespace()
        .nth(7)?
        .parse()
        .ok()?;
    let processors = lines
        .filter(|line| {
            line.strip_prefix("cpu")
                .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
        })
        .count()
        .max(1) as u64;
    Some(steal * STAT_TICK_MICROS / processors)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_frames_keep_the_original_free_time_patience() {
        use std::io::Write;
        for bytes in [vec![3], vec![3, 0, 0, 0, b'a']] {
            let (mut receiver, mut sender) = UnixStream::pair().unwrap();
            sender.write_all(&bytes).unwrap();
            let start = crate::sys::watchdog();
            let mut now = start;
            let result = receive_with(
                &mut receiver,
                Patience::start(start, None, Duration::from_secs(3)),
                || {
                    now += Duration::from_secs(1);
                    (now, None)
                },
                |_, _| Ok(true),
                "a partial login reply",
            );
            assert_eq!(result.err().unwrap().kind(), io::ErrorKind::TimedOut);
            assert_eq!(now.duration_since(start), Duration::from_secs(3));
        }
    }

    #[test]
    fn a_partial_frame_delayed_by_pressure_keeps_its_free_time_budget() {
        use std::io::Write;
        let (mut receiver, mut sender) = UnixStream::pair().unwrap();
        sender.write_all(&[3]).unwrap();
        let start = crate::sys::watchdog();
        let mut seconds = 0;
        let mut looks = 0;
        let packet = receive_with(
            &mut receiver,
            Patience::start(start, Some(Busy::of_group([0; 4])), Duration::from_secs(1)),
            || {
                seconds += 1;
                (
                    start + Duration::from_secs(seconds),
                    Some(Busy::of_group([seconds * 900_000, 0, 0, 0])),
                )
            },
            |_, _| {
                looks += 1;
                if looks == 4 {
                    sender.write_all(&[0, 0, 0, b'a', b'b', b'c'])?;
                }
                Ok(true)
            },
            "a busy login reply",
        )
        .unwrap();
        assert_eq!(packet.body, b"abc");
        assert_eq!(seconds, 3);
    }

    #[test]
    fn complete_frames_and_eof_are_observed_without_spending_patience() {
        use std::io::Write;
        for complete in [true, false] {
            let (mut receiver, mut sender) = UnixStream::pair().unwrap();
            if complete {
                sender.write_all(&[3, 0, 0, 0, b'a', b'b', b'c']).unwrap();
            } else {
                sender.write_all(&[3]).unwrap();
                drop(sender);
            }
            let start = crate::sys::watchdog();
            let result = receive_with(
                &mut receiver,
                Patience::start(start, None, Duration::from_secs(3)),
                || panic!("a complete frame or EOF must be observed immediately"),
                |_, _| Ok(true),
                "a login reply",
            );
            if complete {
                assert_eq!(result.unwrap().body, b"abc");
            } else {
                assert_eq!(result.err().unwrap().kind(), io::ErrorKind::UnexpectedEof);
            }
        }
    }

    /// A wait of `allowed`, driven second by second while the awaited
    /// group waits `waits` milliseconds of each for the machine; the second
    /// at which it ran out of patience, if it did within `seconds`.
    fn exhausted_after(allowed: u64, seconds: u64, waits: [u64; 4]) -> Option<u64> {
        let start = crate::sys::watchdog();
        let mut busy = [0; 4];
        let mut patience = Patience::start(
            start,
            Some(Busy::of_group(busy)),
            Duration::from_secs(allowed),
        );
        (1..=seconds).find(|second| {
            for (total, wait) in busy.iter_mut().zip(waits) {
                *total += wait * 1000;
            }
            patience.observe(
                start + Duration::from_secs(*second),
                Some(Busy::of_group(busy)),
            )
        })
    }

    #[test]
    fn a_login_the_busy_machine_holds_back_is_still_awaited() {
        // A PAM login whose modules read a starved disk, or a preparer whose
        // fork and mounts wait for it: the awaited group waits nine tenths of
        // every second for the disk or a processor, or its guest's host takes
        // the processor.
        for waits in [
            [0, 900, 0, 0],
            [900, 0, 0, 0],
            [0, 0, 900, 0],
            [0, 0, 0, 900],
        ] {
            assert_eq!(exhausted_after(10, 60, waits), None, "{waits:?}");
        }
        assert_eq!(exhausted_after(10, 200, [0, 900, 0, 0]), Some(100));
    }

    #[test]
    fn a_wait_whose_peer_shows_no_wait_for_the_machine_ends_on_time() {
        assert_eq!(exhausted_after(10, 60, [0; 4]), Some(10));
        let start = crate::sys::watchdog();
        let mut patience = Patience::start(start, None, Duration::from_secs(20));
        assert!(!patience.observe(start + Duration::from_secs(19), None));
        assert_eq!(patience.next_look(), Duration::from_secs(1));
        assert!(patience.observe(start + Duration::from_secs(20), None));
    }

    /// The awaited process 77 in `system.slice/login.service` and its
    /// machine, whose pressure files and `/proc/stat` the test writes second
    /// by second as the kernel would; the second at which a wait of
    /// `allowed` ran out of patience, if it did within `seconds`, while the
    /// group and the machine waited `waits` milliseconds of each (group cpu,
    /// io, memory, machine cpu, io, memory, steal).
    fn exhausted_reading(
        group_files: bool,
        machine_files: bool,
        allowed: u64,
        seconds: u64,
        waits: [u64; 7],
    ) -> Option<u64> {
        let root = tempfile::tempdir().unwrap();
        let proc_root = root.path().join("proc");
        let cgroup_root = root.path().join("cgroup");
        let group = cgroup_root.join("system.slice/login.service");
        fs::create_dir_all(proc_root.join("77")).unwrap();
        if machine_files {
            fs::create_dir_all(proc_root.join("pressure")).unwrap();
        }
        if group_files {
            fs::create_dir_all(&group).unwrap();
        }
        seeddesk_root_atomic_file::write(
            proc_root.join("77/cgroup"),
            "0::/system.slice/login.service\n",
        )
        .unwrap();
        let write = |totals: &[u64; 7]| {
            let file = |total: u64| {
                format!("some avg10=0.00 avg60=0.00 avg300=0.00 total={total}\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n")
            };
            for (index, name) in PRESSURE_FILES.into_iter().enumerate() {
                if group_files {
                    seeddesk_root_atomic_file::write(
                        group.join(format!("{name}.pressure")),
                        file(totals[index]),
                    )
                    .unwrap();
                }
                if machine_files {
                    seeddesk_root_atomic_file::write(
                        proc_root.join("pressure").join(name),
                        file(totals[3 + index]),
                    )
                    .unwrap();
                }
            }
            seeddesk_root_atomic_file::write(
                proc_root.join("stat"),
                format!(
                    "cpu  0 0 0 0 0 0 0 {steal} 0 0\ncpu0 0 0 0 0 0 0 0 {steal} 0 0\n",
                    steal = totals[6] / STAT_TICK_MICROS
                ),
            )
            .unwrap();
        };
        let mut totals = [0; 7];
        write(&totals);
        let reader = Reader::at(77, &cgroup_root, &proc_root);
        let start = crate::sys::watchdog();
        let mut patience = Patience::start(start, reader.read(), Duration::from_secs(allowed));
        (1..=seconds).find(|second| {
            for (total, wait) in totals.iter_mut().zip(waits) {
                *total += wait * 1000;
            }
            write(&totals);
            patience.observe(start + Duration::from_secs(*second), reader.read())
        })
    }

    #[test]
    fn an_answer_a_busy_machine_delays_is_awaited_and_a_silent_peer_is_given_up() {
        // A forked preparer, a mount recipe or a display manager's session
        // program whose group waits nine tenths of every second for the
        // machine answers after twenty seconds: awaited, not refused.
        let start = crate::sys::watchdog();
        let (mut now, mut busy) = (start, [0u64; 4]);
        let mut looks = 0;
        let answer = await_answer_with(
            0,
            Patience::start(start, Some(Busy::of_group(busy)), Duration::from_secs(5)),
            || {
                now += Duration::from_secs(1);
                busy[1] += 900_000;
                (now, Some(Busy::of_group(busy)))
            },
            |_, _| {
                looks += 1;
                Ok(looks > 20)
            },
            "the supervisor's preparation",
        );
        assert!(answer.is_ok(), "{answer:?}");
        // One that neither answers nor ends while its group waits for nothing
        // is given up after its five seconds.
        let (mut now, mut looks) = (start, 0);
        let error = await_answer_with(
            0,
            Patience::start(start, Some(Busy::of_group([0; 4])), Duration::from_secs(5)),
            || {
                now += Duration::from_secs(1);
                (now, Some(Busy::of_group([0; 4])))
            },
            |_, _| {
                looks += 1;
                Ok(false)
            },
            "the supervisor's preparation",
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(looks, 5);
        assert!(error
            .to_string()
            .starts_with("the supervisor's preparation neither answered nor ended"));
    }

    #[test]
    fn a_login_whose_group_waits_in_turn_for_a_processor_and_the_disk_on_a_starved_machine_is_awaited(
    ) {
        // The shape of a loaded diagnostic's machine: the
        // machine's processors at 93% and its disk at 61% (`/proc/pressure`
        // some), the awaited group waiting in turn for a processor and for
        // the disk each second. The patience that took the larger of the
        // group's two waits ran out at 45 s.
        assert_eq!(
            exhausted_reading(true, true, 20, 60, [550, 450, 0, 930, 610, 0, 0]),
            None
        );
    }

    #[test]
    fn a_wait_the_awaited_groups_own_figures_miss_shows_in_the_machines() {
        // A lock held by a starved peer, or ext4's journal commit done by a
        // kernel thread outside the group: low group figures, high machine
        // figures, and the machine's count: 70 ms of every second are free.
        assert_eq!(
            exhausted_reading(true, true, 20, 300, [100, 0, 0, 930, 0, 0, 0]),
            Some(286)
        );
        // Processor and disk waits that alternate within one look are both
        // counted, for the group alone too: 100 ms of every second are free.
        assert_eq!(
            exhausted_reading(true, false, 20, 300, [500, 400, 0, 0, 0, 0, 0]),
            Some(200)
        );
    }

    #[test]
    fn a_silent_peer_on_an_idle_machine_is_still_given_up_on_time() {
        assert_eq!(exhausted_reading(true, true, 20, 60, [0; 7]), Some(20));
        // Stolen time is busy time: the host takes the guest's processor
        // nine tenths of every second.
        assert_eq!(
            exhausted_reading(true, true, 20, 300, [0, 0, 0, 0, 0, 0, 900]),
            Some(200)
        );
    }

    /// Moving a login or replacing its group invalidates only that interval;
    /// the new group's next interval still counts both group and machine waits.
    fn group_transition(old_total: u64, new_total: u64, replace: bool) {
        let root = tempfile::tempdir().unwrap();
        let proc_root = root.path().join("proc");
        let cgroup_root = root.path().join("cgroup");
        let old_group = cgroup_root.join("login.service");
        let new_group = cgroup_root.join("session.scope");
        fs::create_dir_all(proc_root.join("77")).unwrap();
        fs::create_dir_all(proc_root.join("pressure")).unwrap();
        fs::create_dir_all(&old_group).unwrap();
        let write_pressure = |directory: &Path, suffix: &str, cpu: u64| {
            for (name, total) in [("cpu", cpu), ("io", 0), ("memory", 0)] {
                seeddesk_root_atomic_file::write(
                    directory.join(format!("{name}{suffix}")),
                    format!("some avg10=0.00 avg60=0.00 avg300=0.00 total={total}\n"),
                )
                .unwrap();
            }
        };
        seeddesk_root_atomic_file::write(proc_root.join("77/cgroup"), "0::/login.service\n")
            .unwrap();
        write_pressure(&old_group, ".pressure", old_total);
        write_pressure(&proc_root.join("pressure"), "", 0);
        let reader = Reader::at(77, &cgroup_root, &proc_root);
        let start = crate::sys::watchdog();
        let mut patience = Patience::start(start, reader.read(), Duration::from_secs(1));

        let current_group = if replace {
            // Retain the old inode so a replacement at the same path is distinct.
            fs::rename(&old_group, cgroup_root.join("retired.service")).unwrap();
            fs::create_dir_all(&old_group).unwrap();
            &old_group
        } else {
            fs::create_dir_all(&new_group).unwrap();
            seeddesk_root_atomic_file::write(proc_root.join("77/cgroup"), "0::/session.scope\n")
                .unwrap();
            &new_group
        };
        write_pressure(current_group, ".pressure", new_total);
        // Quiet machine totals cannot prove how much the changing group waited.
        assert!(!patience.observe(start + Duration::from_secs(1), reader.read()));
        assert_eq!(patience.next_look(), Duration::from_secs(1));

        write_pressure(current_group, ".pressure", new_total + 600_000);
        write_pressure(&proc_root.join("pressure"), "", 750_000);
        assert!(!patience.observe(start + Duration::from_secs(2), reader.read()));
        assert_eq!(patience.next_look(), Duration::from_millis(750));
        assert!(patience.observe(start + Duration::from_millis(2750), reader.read()));
    }

    #[test]
    fn a_changed_group_with_lower_totals_starts_a_new_pressure_interval() {
        group_transition(8_000_000, 100_000, false);
    }

    #[test]
    fn a_changed_group_with_higher_totals_starts_a_new_pressure_interval() {
        group_transition(100_000, 8_000_000, false);
    }

    #[test]
    fn a_changed_group_at_the_same_path_starts_a_new_pressure_interval() {
        group_transition(8_000_000, 100_000, true);
    }

    #[test]
    fn the_awaited_group_and_the_machine_are_read_each_where_it_exists() {
        let root = tempfile::tempdir().unwrap();
        let proc_root = root.path().join("proc");
        let cgroup_root = root.path().join("cgroup");
        fs::create_dir_all(proc_root.join("77")).unwrap();
        fs::create_dir_all(proc_root.join("pressure")).unwrap();
        fs::create_dir_all(cgroup_root.join("system.slice/login.service")).unwrap();
        seeddesk_root_atomic_file::write(
            proc_root.join("77/cgroup"),
            "0::/system.slice/login.service\n",
        )
        .unwrap();
        seeddesk_root_atomic_file::write(
            proc_root.join("stat"),
            "cpu  0 0 0 0 0 0 0 200 0 0\ncpu0 0\ncpu1 0\n",
        )
        .unwrap();
        let file = |total: u64| {
            format!("some avg10=0.00 avg60=0.00 avg300=0.00 total={total}\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n")
        };
        for (name, total) in [("cpu", 1), ("io", 2), ("memory", 3)] {
            seeddesk_root_atomic_file::write(proc_root.join("pressure").join(name), file(total))
                .unwrap();
        }
        let reader = Reader::at(77, &cgroup_root, &proc_root);
        assert_eq!(
            reader.read(),
            Some(Busy {
                group: None,
                group_identity: None,
                machine: Some([1, 2, 3]),
                steal: 1_000_000
            })
        );
        for (name, total) in [("cpu", 4), ("io", 5), ("memory", 6)] {
            seeddesk_root_atomic_file::write(
                cgroup_root.join(format!("system.slice/login.service/{name}.pressure")),
                file(total),
            )
            .unwrap();
        }
        let both = reader.read().unwrap();
        assert_eq!(both.group, Some([4, 5, 6]));
        assert_eq!(both.machine, Some([1, 2, 3]));
        assert_eq!(both.steal, 1_000_000);
        // A service's fixed group, such as logind's, is read the same way.
        let service = Reader::group_at("system.slice/login.service", &cgroup_root, &proc_root);
        assert_eq!(service.read(), Some(both));
        assert_eq!(
            Reader::group_at("system.slice/absent.service", &cgroup_root, &proc_root).read(),
            Some(Busy {
                group: None,
                group_identity: None,
                machine: Some([1, 2, 3]),
                steal: 1_000_000
            })
        );
        fs::remove_dir_all(proc_root.join("pressure")).unwrap();
        assert_eq!(Reader::at(78, &cgroup_root, &proc_root).read(), None);
    }
}
