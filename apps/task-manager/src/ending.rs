//! Ending the task the person chose.
//!
//! The confirmation keeps both its process number and its start time. On
//! confirmation, rustix opens a pidfd before the start time is read again from
//! /proc/<pid>/stat. A changed start time means the chosen task ended and
//! another took its number, so nothing is sent. Once checked, the signal goes
//! through that descriptor: an exit and number reuse after the check cannot
//! redirect it to another task. There is no fallback to signalling by number.
//!
//! rustix supplies safe bindings, so the window remains free of unsafe code
//! and starts no external program to send a signal. Process numbers at or
//! below one are refused before constructing a rustix Pid: zero and negative
//! numbers can designate process groups, and the first process must remain to
//! clean up after everything else.

use crate::system::parse_process_start_ticks;
use rustix::io::Errno;
use rustix::process::{pidfd_open, pidfd_send_signal, Pid, PidfdFlags, Signal};
use std::fs;
use std::io::{Error, ErrorKind};

/// Temporary control of one process, never its process group. Signal
/// acceptance is not evidence that it has stopped or made progress again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // The separate GUI change constructs these explicit actions.
pub enum Suspension {
    Pause,
    Resume,
}

impl Suspension {
    const fn signal(self) -> Signal {
        match self {
            Self::Pause => Signal::STOP,
            Self::Resume => Signal::CONT,
        }
    }
}

#[derive(Clone, Debug)]
struct SuspensionFacts {
    ticks: u64,
    uids: [u32; 4],
    state: crate::system::State,
    protected: bool,
}

const NOT_OWNED: &str = "Only a process running entirely as your user can be paused or resumed.";
const PROTECTED: &str =
    "This process keeps Task Manager or the desktop running and cannot be paused or resumed here.";
const CANNOT_CONTROL: &str = "This task's state cannot be safely paused or resumed here.";

/// Run on the existing reader worker: all /proc checks happen off the window
/// thread. A pidfd is opened before any target facts are read, as for End.
pub fn suspend(pid: i32, ticks: u64, action: Suspension) -> Result<(), crate::locale::Error> {
    suspend_with(
        pid,
        ticks,
        action,
        (
            std::process::id(),
            rustix::process::getuid().as_raw(),
            rustix::process::geteuid().as_raw(),
        ),
        |pid| pidfd_open(pid, PidfdFlags::empty()),
        read_suspension_facts,
        |fd, signal| pidfd_send_signal(fd, signal),
    )
}

fn suspend_with<Handle>(
    pid: i32,
    ticks: u64,
    action: Suspension,
    caller: (u32, u32, u32),
    open: impl FnOnce(Pid) -> Result<Handle, Errno>,
    read: impl FnOnce(i32) -> Result<SuspensionFacts, crate::locale::Error>,
    send: impl FnOnce(&Handle, Signal) -> Result<(), Errno>,
) -> Result<(), crate::locale::Error> {
    if pid <= 0 {
        return Err(refusal(pid));
    }
    if pid == 1 || u32::try_from(pid).ok() == Some(caller.0) {
        return Err(crate::locale::error(PROTECTED, &[]));
    }
    exact_process(
        pid,
        ticks,
        |pid| open(pid).map_err(explain_suspension),
        |pid| read(pid).map(|facts| (facts.ticks, facts)),
        |fd, facts| {
            if facts.protected {
                return Err(crate::locale::error(PROTECTED, &[]));
            }
            if caller.1 != caller.2 || facts.uids.iter().any(|uid| *uid != caller.1) {
                return Err(crate::locale::error(NOT_OWNED, &[]));
            }
            use crate::system::State;
            match (action, facts.state) {
                (
                    Suspension::Pause,
                    State::Running | State::Sleeping | State::Waiting | State::Idle,
                )
                | (
                    Suspension::Resume,
                    State::Running
                    | State::Sleeping
                    | State::Waiting
                    | State::Idle
                    | State::Stopped,
                ) => {}
                (Suspension::Pause, State::Stopped) => {
                    return Err(crate::locale::error("This task is already paused.", &[]));
                }
                _ => return Err(crate::locale::error(CANNOT_CONTROL, &[])),
            }
            send(fd, action.signal()).map_err(explain_suspension)
        },
    )
}

fn read_suspension_facts(pid: i32) -> Result<SuspensionFacts, crate::locale::Error> {
    let status = fs::read_to_string(format!("/proc/{pid}/status")).map_err(explain_read)?;
    let uids = status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))
        .and_then(|line| {
            line.split_whitespace()
                .map(str::parse::<u32>)
                .collect::<Result<Vec<_>, _>>()
                .ok()
        })
        .and_then(|values| <[u32; 4]>::try_from(values).ok())
        .ok_or_else(|| explain_read(ErrorKind::InvalidData.into()))?;
    let protected = core_executable(pid)? || supervision_chain()?.contains(&pid);
    // Read the identity last, so replacement during the credentials/executable
    // reads cannot authorize an unrelated process. The signal still uses fd.
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).map_err(explain_read)?;
    let fields = crate::system::parse_process_stat(&stat)
        .ok_or_else(|| explain_read(ErrorKind::InvalidData.into()))?;
    Ok(SuspensionFacts {
        ticks: fields.start_ticks,
        uids,
        state: fields.state,
        protected,
    })
}

/// Whether `pid` runs one of the desktop's own executables, which nothing in
/// this window may stop or end as part of something larger.
fn core_executable(pid: i32) -> Result<bool, crate::locale::Error> {
    let executable = fs::read_link(format!("/proc/{pid}/exe")).map_err(explain_read)?;
    let name = executable
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    Ok(core_name(name.strip_suffix(" (deleted)").unwrap_or(name)))
}

fn core_name(name: &str) -> bool {
    matches!(
        name,
        "seeddesk" | "seeddesk-desktop" | "seeddesk-app-spawner"
    )
}

/// What ending one process takes down with it, which the question before it
/// has to say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Danger {
    /// The desktop itself runs on it: every open window goes.
    Session,
    /// This window runs on it, or is it.
    Window,
}

/// What ending `pid` takes down, as the list read last has it, or nothing for
/// an ordinary process. `own` is this window's own process.
///
/// This decides only what the question says, so it goes by the names and
/// parents already in the list and reads nothing: the question stands the
/// moment it is asked. What may be ended at all is checked against the machine
/// when the answer is carried out.
pub fn danger(processes: &[crate::system::ProcessReading], own: i32, pid: i32) -> Option<Danger> {
    let find = |pid: i32| processes.iter().find(|row| row.process.pid == pid);
    if core_name(&find(pid)?.process.name) {
        return Some(Danger::Session);
    }
    // Up from this window to the machine's first process. What stands above
    // the desktop holds the desktop.
    let mut under_desktop = false;
    let mut at = own;
    for _ in 0..processes.len() {
        if at <= 1 {
            break;
        }
        let process = &find(at)?.process;
        if at == pid {
            return Some(if under_desktop {
                Danger::Session
            } else {
                Danger::Window
            });
        }
        under_desktop |= core_name(&process.name);
        at = process.parent;
    }
    None
}

/// This window's own process and every process it runs under, up to but not
/// including the machine's first. The walk occurs only on an explicit action,
/// never during painting or polling.
fn supervision_chain() -> Result<std::collections::BTreeSet<i32>, crate::locale::Error> {
    let mut ancestor = std::process::id() as i32;
    let mut chain = std::collections::BTreeSet::new();
    while ancestor > 1 {
        if !chain.insert(ancestor) {
            return Err(explain_read(ErrorKind::InvalidData.into()));
        }
        let stat = fs::read_to_string(format!("/proc/{ancestor}/stat")).map_err(explain_read)?;
        ancestor = crate::system::parse_process_stat(&stat)
            .ok_or_else(|| explain_read(ErrorKind::InvalidData.into()))?
            .parent;
    }
    Ok(chain)
}

fn explain_suspension(error: Errno) -> crate::locale::Error {
    let key = match error {
        Errno::SRCH => ALREADY_ENDED,
        Errno::PERM | Errno::ACCESS => "You do not have permission to pause or resume this task.",
        Errno::NOSYS | Errno::OPNOTSUPP | Errno::NODEV => "This computer cannot safely pause or resume tasks from this window.",
        Errno::MFILE | Errno::NFILE => "Too many files are open. Close some programs and try again.",
        Errno::NOMEM => "There is not enough memory to pause or resume this task. Close some programs and try again.",
        _ => "The machine could not pause or resume this task. Try again.",
    };
    crate::locale::error(key, &[])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    Asked,
    Forced,
}

impl Ending {
    const fn signal(self) -> Signal {
        match self {
            Self::Asked => Signal::TERM,
            Self::Forced => Signal::KILL,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Asked => crate::locale::text("End task"),
            Self::Forced => crate::locale::text("Force end"),
        }
    }
}

/// Send the `ending` signal to the one process `(pid, start_ticks)`. Runs on the window's worker:
/// it reads `/proc`.
///
/// Errors without sending anything for process 1 and anything below it, for a process that has
/// already ended, and where it cannot be verified to be the one meant; and where the machine
/// refuses the signal. It does not refuse the desktop's own processes or this window's: a person
/// may have to end a desktop that hangs, so the question before it warns of what goes with them
/// ([`danger`]). Pausing and ending a whole branch do refuse them ([`suspend`], [`end_branch`]).
pub fn end(pid: i32, start_ticks: u64, ending: Ending) -> Result<(), crate::locale::Error> {
    end_with(
        pid,
        start_ticks,
        ending,
        |pid| pidfd_open(pid, PidfdFlags::empty()),
        read_start_ticks,
        |fd, signal| pidfd_send_signal(fd, signal),
    )
}

/// Keep the order and the descriptor lifetime in one place. Injected operations
/// let tests exercise exit and reuse at each boundary without racing the kernel.
fn end_with<Handle>(
    pid: i32,
    start_ticks: u64,
    ending: Ending,
    open: impl FnOnce(Pid) -> Result<Handle, Errno>,
    read: impl FnOnce(i32) -> Result<u64, crate::locale::Error>,
    send: impl FnOnce(&Handle, Signal) -> Result<(), Errno>,
) -> Result<(), crate::locale::Error> {
    exact_process(
        pid,
        start_ticks,
        |pid| open(pid).map_err(explain),
        |pid| read(pid).map(|ticks| (ticks, ())),
        |fd, ()| send(fd, ending.signal()).map_err(explain),
    )
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BranchEnded {
    pub signalled: usize,
    pub gone: usize,
    pub failed: usize,
    pub first_failure: Option<crate::locale::Error>,
}

const PROTECTED_BRANCH: &str =
    "Something in it keeps Task Manager or the desktop running, so nothing was ended.";

/// End `members` in order via `end`; refuses the whole branch before sending any signal if any
/// member is PID 1, a desktop executable, this process/ancestor, or if the supervision chain cannot
/// be read.
pub fn end_branch(
    members: &[(i32, u64)],
    ending: Ending,
) -> Result<BranchEnded, crate::locale::Error> {
    end_branch_with(
        members,
        supervision_chain,
        |pid| core_executable(pid).unwrap_or(false),
        |pid, ticks| end(pid, ticks, ending),
    )
}

fn end_branch_with(
    members: &[(i32, u64)],
    chain: impl FnOnce() -> Result<std::collections::BTreeSet<i32>, crate::locale::Error>,
    core: impl Fn(i32) -> bool,
    mut end_one: impl FnMut(i32, u64) -> Result<(), crate::locale::Error>,
) -> Result<BranchEnded, crate::locale::Error> {
    // A process whose executable cannot be read belongs to another account
    // or has gone; neither is the desktop's own, and the signal tells which.
    let chain = chain()?;
    if members
        .iter()
        .any(|(pid, _)| *pid <= 1 || chain.contains(pid) || core(*pid))
    {
        return Err(crate::locale::error(PROTECTED_BRANCH, &[]));
    }
    let mut ended = BranchEnded::default();
    for (pid, ticks) in members {
        match end_one(*pid, *ticks) {
            Ok(()) => ended.signalled += 1,
            Err(reason) if reason == ALREADY_ENDED => ended.gone += 1,
            Err(reason) => {
                ended.failed += 1;
                ended.first_failure.get_or_insert(reason);
            }
        }
    }
    Ok(ended)
}

/// Both permanent and temporary actions use this one identity fence.
fn exact_process<Handle, Facts>(
    pid: i32,
    start_ticks: u64,
    open: impl FnOnce(Pid) -> Result<Handle, crate::locale::Error>,
    read: impl FnOnce(i32) -> Result<(u64, Facts), crate::locale::Error>,
    act: impl FnOnce(&Handle, Facts) -> Result<(), crate::locale::Error>,
) -> Result<(), crate::locale::Error> {
    if pid <= 1 {
        return Err(refusal(pid));
    }
    let fd = open(Pid::from_raw(pid).expect("a process number greater than one"))?;
    // Opening first pins the signal target. Reading first would leave a gap in
    // which a new process could take this number before the descriptor opened.
    let (actual, facts) = read(pid)?;
    if actual != start_ticks {
        return Err(crate::locale::error(ALREADY_ENDED, &[]));
    }
    act(&fd, facts)
}

const ALREADY_ENDED: &str = "This task has already ended.";

fn read_start_ticks(pid: i32) -> Result<u64, crate::locale::Error> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).map_err(explain_read)?;
    parse_process_start_ticks(&stat).ok_or_else(|| explain_read(ErrorKind::InvalidData.into()))
}

fn explain_read(error: Error) -> crate::locale::Error {
    if error.raw_os_error() == Some(Errno::SRCH.raw_os_error()) {
        return crate::locale::error(ALREADY_ENDED, &[]);
    }
    let key = match error.kind() {
        ErrorKind::NotFound => ALREADY_ENDED,
        ErrorKind::PermissionDenied => {
            "You do not have permission to check this task, so nothing was sent."
        }
        _ => "This window could not check which task it is, so nothing was sent. Try again.",
    };
    crate::locale::error(key, &[])
}

fn refusal(pid: i32) -> crate::locale::Error {
    if pid == 1 {
        crate::locale::error("The machine's first process cannot be ended: everything else on the machine is started by it.", &[])
    } else {
        crate::locale::error(
            "{pid} does not name one process, so nothing was sent anywhere.",
            &[("pid", &(pid).to_string())],
        )
    }
}

fn explain(error: Errno) -> crate::locale::Error {
    let key = match error {
        Errno::SRCH => ALREADY_ENDED,
        Errno::PERM | Errno::ACCESS => "You do not have permission to end this task.",
        Errno::NOSYS | Errno::OPNOTSUPP | Errno::NODEV => {
            "This computer cannot safely end tasks from this window."
        }
        Errno::MFILE | Errno::NFILE => {
            "Too many files are open. Close some programs and try again."
        }
        Errno::NOMEM => {
            "There is not enough memory to end this task. Close some programs and try again."
        }
        _ => "The machine could not end this task. Try again.",
    };
    crate::locale::error(key, &[])
}

#[cfg(test)]
mod tests {
    use super::{end, end_with, explain, explain_read, read_start_ticks, Ending, ALREADY_ENDED};
    use rustix::io::Errno;
    use rustix::process::Signal;
    use std::cell::RefCell;
    use std::io::ErrorKind;
    use std::io::{BufRead, BufReader};
    use std::os::unix::process::ExitStatusExt;
    use std::process::{Command, Stdio};

    fn facts(action: super::Suspension) -> super::SuspensionFacts {
        super::SuspensionFacts {
            ticks: 9876,
            uids: [1000; 4],
            state: if action == super::Suspension::Resume {
                crate::system::State::Stopped
            } else {
                crate::system::State::Sleeping
            },
            protected: false,
        }
    }

    #[test]
    fn temporary_signals_open_then_check_exact_identity_then_send_through_that_handle() {
        use super::{suspend_with, Suspension};
        for action in [Suspension::Pause, Suspension::Resume] {
            let steps = RefCell::new(Vec::new());
            suspend_with(
                42,
                9876,
                action,
                (100, 1000, 1000),
                |pid| {
                    assert_eq!(pid.as_raw_pid(), 42);
                    steps.borrow_mut().push("open");
                    Ok("pinned process")
                },
                |pid| {
                    assert_eq!(pid, 42);
                    steps.borrow_mut().push("facts");
                    Ok(facts(action))
                },
                |fd, signal| {
                    assert_eq!(*fd, "pinned process");
                    assert_eq!(
                        signal,
                        if action == Suspension::Pause {
                            Signal::STOP
                        } else {
                            Signal::CONT
                        }
                    );
                    steps.borrow_mut().push("send");
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(*steps.borrow(), ["open", "facts", "send"]);
        }
    }

    #[test]
    fn temporary_signals_refuse_groups_self_foreign_credentials_protected_and_uncheckable_tasks() {
        use super::{suspend_with, Suspension};
        for action in [Suspension::Pause, Suspension::Resume] {
            for pid in [i32::MIN, -1, 0, 1, 100] {
                assert!(suspend_with::<()>(
                    pid,
                    9876,
                    action,
                    (100, 1000, 1000),
                    |_| panic!("protected IDs never open"),
                    |_| panic!("never read"),
                    |_, _| panic!("never send")
                )
                .is_err());
            }
            let mut ineligible = Vec::new();
            let mut replaced = facts(action);
            replaced.ticks += 1;
            ineligible.push(replaced);
            for index in 0..4 {
                let mut foreign = facts(action);
                foreign.uids[index] = 0;
                ineligible.push(foreign);
            }
            let mut protected = facts(action);
            protected.protected = true;
            ineligible.push(protected);
            for state in [
                crate::system::State::Traced,
                crate::system::State::Zombie,
                crate::system::State::Dead,
                crate::system::State::Unknown,
            ] {
                let mut invalid = facts(action);
                invalid.state = state;
                ineligible.push(invalid);
            }
            for invalid in ineligible {
                assert!(suspend_with(
                    42,
                    9876,
                    action,
                    (100, 1000, 1000),
                    |_| Ok(()),
                    |_| Ok(invalid),
                    |_, _| panic!("a refused target is never signalled")
                )
                .is_err());
            }
            assert!(suspend_with(
                42,
                9876,
                action,
                (100, 1000, 0),
                |_| Ok(()),
                |_| Ok(facts(action)),
                |_, _| panic!("an elevated caller never signals")
            )
            .is_err());
            assert!(suspend_with(
                42,
                9876,
                action,
                (100, 1000, 1000),
                |_| Ok(()),
                |_| Err(explain_read(ErrorKind::PermissionDenied.into())),
                |_, _| panic!("unreadable identity never signals")
            )
            .is_err());
            for error in [Errno::SRCH, Errno::PERM, Errno::NOSYS, Errno::IO] {
                assert_eq!(
                    suspend_with::<()>(
                        42,
                        9876,
                        action,
                        (100, 1000, 1000),
                        |_| Err(error),
                        |_| panic!("failed open never reads"),
                        |_, _| panic!("failed open never signals")
                    ),
                    Err(super::explain_suspension(error))
                );
                assert_eq!(
                    suspend_with(
                        42,
                        9876,
                        action,
                        (100, 1000, 1000),
                        |_| Ok(()),
                        |_| Ok(facts(action)),
                        |_, _| Err(error)
                    ),
                    Err(super::explain_suspension(error))
                );
            }
        }
    }

    #[test]
    fn resume_can_cancel_a_pending_stop_before_the_kernel_reports_stopped() {
        let mut waiting = facts(super::Suspension::Resume);
        waiting.state = crate::system::State::Waiting;
        super::suspend_with(
            42,
            9876,
            super::Suspension::Resume,
            (100, 1000, 1000),
            |_| Ok(()),
            |_| Ok(waiting),
            |_, signal| {
                assert_eq!(signal, Signal::CONT);
                Ok(())
            },
        )
        .unwrap();
    }

    #[test]
    fn an_owned_child_really_stops_and_continues_before_completing_its_work() {
        use rustix::process::{waitpid, Pid, WaitOptions};
        use std::io::Write;
        let mut child = Task(
            Command::new("sh")
                .arg("-c")
                .arg("printf 'ready\\n'; read answer; printf 'continued:%s\\n' \"$answer\"")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        assert_eq!(line, "ready\n");
        let pid = i32::try_from(child.id()).unwrap();
        let ticks = read_start_ticks(pid).unwrap();
        for action in [super::Suspension::Pause, super::Suspension::Resume] {
            assert_eq!(
                super::suspend(pid, ticks.wrapping_add(1), action),
                Err(ALREADY_ENDED.into())
            );
        }
        super::suspend(pid, ticks, super::Suspension::Pause).unwrap();
        let stopped = waitpid(Pid::from_raw(pid), WaitOptions::UNTRACED)
            .unwrap()
            .unwrap()
            .1;
        assert_eq!(stopped.stopping_signal(), Some(19));
        assert_eq!(
            super::read_suspension_facts(pid).unwrap().state,
            crate::system::State::Stopped
        );
        super::suspend(pid, ticks, super::Suspension::Resume).unwrap();
        let resumed = waitpid(Pid::from_raw(pid), WaitOptions::CONTINUED)
            .unwrap()
            .unwrap()
            .1;
        assert!(resumed.continued());
        child.stdin.take().unwrap().write_all(b"go\n").unwrap();
        line.clear();
        output.read_line(&mut line).unwrap();
        assert_eq!(line, "continued:go\n");
        assert!(child.wait().unwrap().success());
    }

    #[test]
    fn the_two_endings_are_two_different_signals_with_their_own_words() {
        assert_eq!(Ending::Asked.signal(), Signal::TERM);
        assert_eq!(Ending::Forced.signal(), Signal::KILL);
        assert_eq!(Ending::Asked.label(), "End task");
        assert_eq!(Ending::Forced.label(), "Force end");
        assert_ne!(Ending::Asked, Ending::Forced);
    }

    #[test]
    fn nothing_is_ever_sent_to_a_process_group_or_to_the_first_process() {
        for pid in [0, -1, -1000, i32::MIN] {
            let refused = end(pid, 0, Ending::Forced).expect_err("a group is not a process");
            assert!(
                refused.contains("nothing was sent"),
                "{pid} was answered with {refused:?}"
            );
        }
        let first = end(1, 0, Ending::Asked).expect_err("the first process stands");
        assert!(first.contains("first process"), "{first:?}");
    }

    #[test]
    fn the_descriptor_is_opened_before_identity_is_read_and_is_the_signal_target() {
        for ending in [Ending::Asked, Ending::Forced] {
            let steps = RefCell::new(Vec::new());
            end_with(
                42,
                9876,
                ending,
                |pid| {
                    assert_eq!(pid.as_raw_pid(), 42);
                    steps.borrow_mut().push("open");
                    Ok("the opened descriptor")
                },
                |pid| {
                    assert_eq!(pid, 42);
                    steps.borrow_mut().push("read");
                    Ok(9876)
                },
                |fd, signal| {
                    assert_eq!(*fd, "the opened descriptor");
                    assert_eq!(signal, ending.signal());
                    steps.borrow_mut().push("send");
                    Ok(())
                },
            )
            .expect("the identity matches");
            assert_eq!(steps.into_inner(), ["open", "read", "send"]);
        }
    }

    #[test]
    fn a_changed_or_unreadable_start_time_sends_nothing() {
        for start in [
            Ok(9877),
            Err(ALREADY_ENDED.to_owned().into()),
            Err(explain_read(ErrorKind::PermissionDenied.into())),
            Err(explain_read(ErrorKind::InvalidData.into())),
        ] {
            let expected = start
                .as_ref()
                .err()
                .cloned()
                .unwrap_or_else(|| ALREADY_ENDED.to_owned().into());
            assert_eq!(
                end_with(
                    42,
                    9876,
                    Ending::Forced,
                    |_| Ok(()),
                    |_| start,
                    |_, _| panic!("an unchecked task must never be signalled")
                ),
                Err(expected)
            );
        }
    }

    #[test]
    fn failures_are_explained_in_plain_words_at_both_system_calls() {
        for (error, words) in [
            (Errno::SRCH, ALREADY_ENDED),
            (Errno::PERM, "You do not have permission to end this task."),
            (
                Errno::ACCESS,
                "You do not have permission to end this task.",
            ),
            (
                Errno::NOSYS,
                "This computer cannot safely end tasks from this window.",
            ),
            (Errno::IO, "The machine could not end this task. Try again."),
        ] {
            assert_eq!(explain(error), words);
            assert_eq!(
                end_with::<()>(
                    42,
                    9876,
                    Ending::Asked,
                    |_| Err(error),
                    |_| panic!("a failed open must not read"),
                    |_, _| panic!("a failed open must not signal")
                ),
                Err(words.to_owned().into())
            );
            assert_eq!(
                end_with(
                    42,
                    9876,
                    Ending::Asked,
                    |_| Ok(()),
                    |_| Ok(9876),
                    |_, _| Err(error)
                ),
                Err(words.to_owned().into())
            );
        }
        assert_eq!(explain_read(ErrorKind::NotFound.into()), ALREADY_ENDED);
        assert_eq!(
            explain_read(std::io::Error::from_raw_os_error(
                Errno::SRCH.raw_os_error()
            )),
            ALREADY_ENDED
        );
        assert_eq!(
            explain_read(ErrorKind::PermissionDenied.into()),
            "You do not have permission to check this task, so nothing was sent."
        );
        assert!(explain_read(ErrorKind::InvalidData.into()).contains("nothing was sent"));
    }

    /// Reap the fixture even if a regression makes a signal or assertion fail.
    struct Task(std::process::Child);

    impl Drop for Task {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    impl std::ops::Deref for Task {
        type Target = std::process::Child;
        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }

    impl std::ops::DerefMut for Task {
        fn deref_mut(&mut self) -> &mut Self::Target {
            &mut self.0
        }
    }

    #[test]
    fn a_live_task_with_a_different_start_time_is_not_signalled() {
        let mut child = Task(
            Command::new("sleep")
                .arg("infinity")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("a process to end"),
        );
        let pid = i32::try_from(child.id()).expect("a PID fits in an i32");
        let start = read_start_ticks(pid).expect("the live task's start time");
        assert_eq!(
            end(pid, start.wrapping_add(1), Ending::Forced),
            Err(ALREADY_ENDED.to_owned().into())
        );
        assert!(child.try_wait().expect("the task can be checked").is_none());
    }

    #[test]
    fn a_task_that_is_ended_really_stops() {
        let mut child = Task(
            Command::new("sleep")
                .arg("infinity")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("a process to end"),
        );
        let pid = i32::try_from(child.id()).expect("a PID fits in an i32");
        let start = read_start_ticks(pid).expect("the live task's start time");
        end(pid, start, Ending::Asked).expect("ending our own child is allowed");
        let status = child.wait().expect("the ended child is collected");
        assert_eq!(
            status.signal(),
            Some(15),
            "the task was asked to close and did"
        );
    }

    #[test]
    fn a_task_that_will_not_go_is_forced() {
        // Wait for 'trapped' before signalling so SIGTERM cannot arrive before the shell sets trap
        // '' TERM.
        let mut child = Task(
            Command::new("sh")
                .arg("-c")
                .arg("trap '' TERM; echo trapped; exec sleep infinity")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .expect("a process to end"),
        );
        let mut trapped = String::new();
        BufReader::new(child.stdout.take().expect("the shell writes to us"))
            .read_line(&mut trapped)
            .expect("the shell says when it is ignoring being asked");
        assert_eq!(
            trapped.trim(),
            "trapped",
            "the shell has to reach its trap before it is asked anything"
        );
        let pid = i32::try_from(child.id()).expect("a PID fits in an i32");
        let start = read_start_ticks(pid).expect("the live task's start time");
        end(pid, start, Ending::Asked).expect("asking is allowed");
        assert!(
            child
                .try_wait()
                .expect("the child can be looked at")
                .is_none(),
            "a task that ignores being asked is still there"
        );
        end(pid, start, Ending::Forced).expect("forcing is allowed");
        let status = child.wait().expect("the forced child is collected");
        assert_eq!(status.signal(), Some(9));
    }

    #[test]
    fn the_danger_of_ending_a_process_is_what_runs_on_it() {
        use super::{danger, Danger};
        let process = |pid: i32, parent: i32, name: &str| crate::system::ProcessReading {
            process: crate::system::Process {
                pid,
                parent,
                name: name.into(),
                ..Default::default()
            },
            ..Default::default()
        };
        // The window, started from a terminal on the desktop.
        let mut list = vec![
            process(1, 0, "systemd"),
            process(10, 1, "seeddesk-session"),
            process(11, 10, "seeddesk"),
            process(12, 11, "seeddesk-desktop"),
            process(13, 11, "seeddesk-app-spawner"),
            process(20, 13, "app-seedterm"),
            process(21, 20, "bash"),
            process(22, 21, "app-task-manager"),
            process(30, 13, "browser"),
        ];
        for (pid, expected) in [
            (1, None),
            (10, Some(Danger::Session)),
            (11, Some(Danger::Session)),
            (12, Some(Danger::Session)),
            (13, Some(Danger::Session)),
            (20, Some(Danger::Window)),
            (21, Some(Danger::Window)),
            (22, Some(Danger::Window)),
            (30, None),
            (99, None),
        ] {
            assert_eq!(danger(&list, 22, pid), expected, "{pid}");
        }
        // Parents that name each other end the walk all the same.
        list[6].process.parent = 22;
        assert_eq!(danger(&list, 22, 20), None);
    }

    #[test]
    fn a_branch_holding_anything_that_keeps_the_desktop_running_is_not_touched() {
        let chain = || Ok(std::collections::BTreeSet::from([500, 400]));
        for (members, core) in [
            (vec![(10, 1), (400, 2)], None),
            (vec![(10, 1), (1, 0)], None),
            (vec![(10, 1), (11, 3)], Some(11)),
        ] {
            let sent = RefCell::new(Vec::new());
            let outcome = super::end_branch_with(
                &members,
                chain,
                |pid| Some(pid) == core,
                |pid, _| {
                    sent.borrow_mut().push(pid);
                    Ok(())
                },
            );
            assert_eq!(outcome.unwrap_err(), super::PROTECTED_BRANCH, "{members:?}");
            assert!(
                sent.borrow().is_empty(),
                "nothing at all is sent: {members:?}"
            );
        }
    }

    #[test]
    fn a_branch_is_ended_in_order_and_counts_what_had_ended_and_what_refused() {
        let sent = RefCell::new(Vec::new());
        let ended = super::end_branch_with(
            &[(10, 1), (11, 2), (12, 3), (13, 4)],
            || Ok(std::collections::BTreeSet::new()),
            |_| false,
            |pid, ticks| {
                sent.borrow_mut().push((pid, ticks));
                match pid {
                    11 => Err(crate::locale::error(ALREADY_ENDED, &[])),
                    12 => Err(explain(Errno::PERM)),
                    _ => Ok(()),
                }
            },
        )
        .expect("an unprotected branch is ended");
        assert_eq!(*sent.borrow(), [(10, 1), (11, 2), (12, 3), (13, 4)]);
        assert_eq!((ended.signalled, ended.gone, ended.failed), (2, 1, 1));
        assert_eq!(
            ended.first_failure.unwrap(),
            "You do not have permission to end this task."
        );
    }
}
