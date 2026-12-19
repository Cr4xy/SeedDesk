//! Fixed root console opener. PAM opens the login; once logind names it, the
//! opener prepares it and starts the account's session supervisor itself,
//! then ends the login and returns the seat when the supervisor has ended.
//! A package update replaces a running opener in place: asked by the
//! package's configure step, it re-executes the installed opener in the same
//! unit process, which carries on watching the same login.
use super::{cleanup, login, policy, session, sys, wire};
use std::{
    ffi::c_int,
    fs::{self, File},
    io::{self, Read},
    os::{
        fd::{AsFd, AsRawFd, FromRawFd, OwnedFd},
        unix::{fs::FileTypeExt, net::UnixStream},
    },
    path::Path,
    process::Stdio,
    time::Duration,
};

pub const EXECUTABLE: &str = "/usr/lib/seeddesk/spawner/seeddesk-spawner";
/// The argument a running opener passes the installed one it re-executes as,
/// followed by the handoff version and the login's state, so that opener
/// carries on watching this login.
pub const CONTINUE_ARGUMENT: &str = "--continue";
const CONTINUE_VERSION: &str = "v1";
/// Which opener watches the console login, and that it continues as the
/// newly installed opener when asked: its PID, its start time and the handoff
/// versions it understands, one a line.
pub const OPENER_RECORD: &str = "/run/seeddesk/console-opener-v1";
/// The signal asking an opener to continue as the installed one. It is
/// blocked before anything else, so it can never end the login.
const HANDOFF_SIGNAL: c_int = sys::SIGUSR1;

/// How the unit or this opener's predecessor started this opener.
#[derive(Debug, PartialEq, Eq)]
enum Start {
    /// The unit's own start: open a login, returning to the parallel login
    /// active right now.
    Unit,
    /// The predecessor in this unit process handed its login over.
    Continue(Continuation),
}

/// What a predecessor hands over: the processes it watches and the numbers of
/// the descriptors it leaves open for them, whether readiness was already
/// announced and the core limit the login had before the opener confined
/// itself; with the login and the parallel login to return to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Numbers {
    child: i32,
    supervisor: i32,
    guard: i32,
    announced: bool,
    core: sys::Rlimit,
    /// The PAM child's pidfd, its standard input, the supervisor's and the
    /// guard's pidfds and the supervisor's gate.
    fds: [c_int; 5],
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct Continuation {
    numbers: Numbers,
    login: String,
    return_to: Option<String>,
}
impl Continuation {
    fn encode(&self) -> String {
        let n = self.numbers;
        format!(
            "{},{},{},{},{},{},{},{},{},{},{},{},{}",
            n.child,
            n.supervisor,
            n.guard,
            u8::from(n.announced),
            n.core.current,
            n.core.maximum,
            n.fds[0],
            n.fds[1],
            n.fds[2],
            n.fds[3],
            n.fds[4],
            self.login,
            self.return_to.as_deref().unwrap_or("-")
        )
    }
    fn parse(text: &[u8]) -> io::Result<Self> {
        let invalid = || wire::invalid("the predecessor's handoff is malformed");
        let text = std::str::from_utf8(text).map_err(|_| invalid())?;
        let fields: Vec<_> = text.split(',').collect();
        let [child, supervisor, guard, announced, current, maximum, leader, leader_gate, supervisor_fd, guard_fd, gate, login, return_to] =
            fields.as_slice()
        else {
            return Err(invalid());
        };
        let fd = |value: &str| {
            value
                .parse::<c_int>()
                .ok()
                .filter(|fd| (3..1024).contains(fd))
                .ok_or_else(invalid)
        };
        let fds = [
            fd(leader)?,
            fd(leader_gate)?,
            fd(supervisor_fd)?,
            fd(guard_fd)?,
            fd(gate)?,
        ];
        if (1..fds.len()).any(|index| fds[..index].contains(&fds[index])) {
            return Err(invalid());
        }
        let pid = |value: &str| {
            value
                .parse::<i32>()
                .ok()
                .filter(|pid| *pid > 1)
                .ok_or_else(invalid)
        };
        let id = |value: &str| {
            (!value.is_empty()
                && value.len() <= 64
                && value.bytes().all(|b| b.is_ascii_alphanumeric()))
            .then(|| value.to_owned())
            .ok_or_else(invalid)
        };
        Ok(Self {
            numbers: Numbers {
                child: pid(child)?,
                supervisor: pid(supervisor)?,
                guard: pid(guard)?,
                announced: match *announced {
                    "0" => false,
                    "1" => true,
                    _ => return Err(invalid()),
                },
                core: sys::Rlimit {
                    current: current.parse().map_err(|_| invalid())?,
                    maximum: maximum.parse().map_err(|_| invalid())?,
                },
                fds,
            },
            login: id(login)?,
            return_to: if *return_to == "-" {
                None
            } else {
                Some(id(return_to)?)
            },
        })
    }
}

fn start(arguments: &[std::ffi::OsString], user: &[u8]) -> io::Result<Start> {
    let words: Vec<_> = arguments
        .iter()
        .map(|word| word.as_encoded_bytes())
        .collect();
    match words.as_slice() {
        [account] if *account == user => Ok(Start::Unit),
        [account, flag, version, state]
            if *account == user
                && *flag == CONTINUE_ARGUMENT.as_bytes()
                && *version == CONTINUE_VERSION.as_bytes() =>
        {
            Ok(Start::Continue(Continuation::parse(state)?))
        }
        _ => Err(wire::invalid(
            "the console opener accepts only the installed account",
        )),
    }
}

/// Block the handoff signal and receive it as a descriptor instead. Its
/// default would end this process, and with it the login's custody.
fn handoff_signals() -> io::Result<File> {
    let mask: u64 = 1 << (HANDOFF_SIGNAL - 1);
    // SAFETY: rt_sigprocmask and signalfd4 read only the mask they are given.
    sys::checked(unsafe {
        sys::syscall(
            sys::SYS_RT_SIGPROCMASK,
            sys::SIG_BLOCK,
            &raw const mask,
            std::ptr::null::<u64>(),
            8usize,
        )
    } as c_int)?;
    let fd = unsafe {
        sys::syscall(
            sys::SYS_SIGNALFD4,
            -1,
            &raw const mask,
            8usize,
            sys::O_CLOEXEC | sys::O_NONBLOCK,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: signalfd4 just returned this descriptor, owned only here.
    Ok(unsafe { File::from_raw_fd(fd as c_int) })
}

/// Whether a pending handoff request was taken off the signal descriptor.
fn take_handoff_request(signals: &mut File) -> bool {
    let mut asked = false;
    let mut information = [0u8; 128];
    while let Ok(128) = signals.read(&mut information) {
        asked = true;
    }
    asked
}

/// When `pid` started, in clock ticks after boot.
fn start_ticks(pid: i32) -> io::Result<u64> {
    fs::read_to_string(format!("/proc/{pid}/stat"))?
        .rsplit_once(") ")
        .and_then(|(_, tail)| tail.split_whitespace().nth(19))
        .and_then(|value| value.parse::<u64>().ok())
        .ok_or_else(|| wire::invalid("a process has no start time"))
}

fn publish_opener() -> io::Result<()> {
    let pid = std::process::id() as i32;
    login::publish_root_file(
        Path::new(OPENER_RECORD),
        &format!("1\n{pid}\n{}\n{CONTINUE_VERSION}\n", start_ticks(pid)?),
    )
}

/// Retire this opener's record once its login ended; a record naming another
/// process stays.
fn retire_opener() {
    let own = std::process::id().to_string();
    if fs::read_to_string(OPENER_RECORD)
        .is_ok_and(|record| record.lines().nth(1) == Some(own.as_str()))
    {
        let _ = fs::remove_file(OPENER_RECORD);
    }
}

/// The running opener a package's configure step may ask to continue as the
/// installed one: the record's PID, pinned and checked against its start time
/// and its unit, and only when it states this version.
fn recorded_opener(record: &str) -> Option<(i32, u64)> {
    let lines: Vec<_> = record.lines().collect();
    let [version, pid, ticks, versions @ ..] = lines.as_slice() else {
        return None;
    };
    if *version != "1" || !versions.contains(&CONTINUE_VERSION) {
        return None;
    }
    Some((
        pid.parse().ok().filter(|pid| *pid > 1)?,
        ticks.parse().ok()?,
    ))
}
fn opener_unit(document: &str) -> bool {
    document
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .and_then(|group| group.rsplit('/').next())
        .is_some_and(|unit| unit.starts_with("seeddesk-login@") && unit.ends_with(".service"))
}

/// The package's configure step: ask the running console opener, if one
/// recorded that it can, to continue its login as the installed opener. An
/// opener that predates this records nothing and is left alone.
pub fn hand_over_running() -> io::Result<()> {
    if sys::euid() != 0 {
        return Err(wire::invalid(
            "handing over the console opener requires root",
        ));
    }
    let record = match policy::protected(Path::new(OPENER_RECORD)) {
        Ok(metadata) if metadata.is_file() && metadata.len() <= 1024 => {
            fs::read_to_string(OPENER_RECORD)?
        }
        Ok(_) => return Err(wire::invalid("the console opener record is unprotected")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let Some((pid, ticks)) = recorded_opener(&record) else {
        return Ok(());
    };
    let Ok(pidfd) = sys::login_pidfd(pid) else {
        return Ok(());
    };
    // Pinned first, then checked: a reused PID never receives the request.
    if start_ticks(pid).ok() != Some(ticks)
        || !opener_unit(&fs::read_to_string(format!("/proc/{pid}/cgroup"))?)
    {
        return Ok(());
    }
    sys::signal_pidfd(pidfd.as_fd(), HANDOFF_SIGNAL)
}

/// What confines this opener once its login is prepared, in order. From then
/// on it only waits on pidfds, signals the account's programs at logout, asks
/// root-owned services and logind as uid 0, and runs fixed programs. A program
/// it execs regains root's full set, which the installed opener continuing
/// this login needs to confine itself again. So neither the bounding set,
/// no-new-privileges, a seccomp filter nor securebits narrow it, and
/// securebits would also reach every program of the login. Nor does its unit
/// set LimitCORE: the PAM leader would inherit it, and the login's programs
/// take the leader's limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Confinement {
    /// No other uid 0 process lacking its capabilities can trace or read it.
    NotDumpable,
    /// It writes no core file; its soft limit travels to a continuing opener.
    NoCoreFile,
    NoAmbientCapabilities,
    /// Effective and permitted capabilities: only these, nothing inheritable.
    KeepOnly(u64),
}
/// Ending the login's programs signals processes of the account.
const CAP_KILL: u64 = 1 << 5;
const CONFINEMENT: [Confinement; 4] = [
    Confinement::NotDumpable,
    Confinement::NoCoreFile,
    Confinement::NoAmbientCapabilities,
    Confinement::KeepOnly(CAP_KILL),
];
fn confine(step: impl FnMut(Confinement) -> io::Result<()>) -> io::Result<()> {
    CONFINEMENT.into_iter().try_for_each(step)
}
/// Apply one step; `core` keeps the soft core limit the opener had.
fn apply(confinement: Confinement, core: &mut Option<sys::Rlimit>) -> io::Result<()> {
    match confinement {
        Confinement::NotDumpable => sys::set_not_dumpable(),
        Confinement::NoCoreFile => {
            let limit = sys::limit(sys::RLIMIT_CORE)?;
            *core = Some(limit);
            let none = sys::Rlimit {
                current: 0,
                maximum: limit.maximum,
            };
            sys::set_limit(sys::RLIMIT_CORE, &none)
        }
        Confinement::NoAmbientCapabilities => sys::clear_ambient_capabilities(),
        Confinement::KeepOnly(mask) => sys::capabilities(mask),
    }
}

/// The login's supervisor and guard, which the opener's preparer child
/// started and which come back to this opener once that child has ended.
struct Prepared {
    supervisor_pid: i32,
    supervisor: OwnedFd,
    guard_pid: i32,
    guard: OwnedFd,
}

/// Prepare the login in a child of its own: it unshares its own mount
/// namespace, which this opener keeps, and its supervisor and guard outlive
/// it in the login's groups.
fn prepare(
    account: &mut policy::Account,
    facts: &login::Facts,
    leader: &OwnedFd,
    checkout: &str,
    gate: OwnedFd,
) -> io::Result<Prepared> {
    let (mut parent, mut child) = UnixStream::pair()?;
    let pid = unsafe { sys::fork() };
    if pid < 0 {
        return Err(io::Error::last_os_error());
    }
    if pid == 0 {
        drop(parent);
        let started = session::start(
            account,
            facts,
            leader,
            checkout,
            session::Route::Console { gate },
            super::capability::LOGIN_CONTRACT,
        );
        let mut answer = wire::Writer::default();
        let fds = match &started {
            Ok(started) => {
                answer.byte(0);
                answer.u32(started.supervisor.pid as u32);
                answer.u32(started.supervisor.guard_pid as u32);
                vec![
                    started.supervisor.pidfd.as_raw_fd(),
                    started.supervisor.guard.as_raw_fd(),
                ]
            }
            Err(error) => {
                answer.byte(1);
                answer.bytes(error.to_string().as_bytes());
                Vec::new()
            }
        };
        let _ = wire::send(&mut child, &answer.0, &fds);
        unsafe { sys::_exit(0) }
    }
    drop(child);
    drop(gate);
    let answer = await_preparation(&mut parent, pid);
    if answer.is_err() {
        let _ = sys::send_signal(pid, sys::SIGKILL);
    }
    let _ = sys::wait_child(pid, 0);
    let mut answer = answer?;
    let mut reader = wire::Reader(&answer.body);
    if reader.byte()? != 0 {
        return Err(io::Error::other(
            String::from_utf8_lossy(reader.bytes()?).into_owned(),
        ));
    }
    let supervisor_pid = reader.u32()? as i32;
    let guard_pid = reader.u32()? as i32;
    reader.finish()?;
    if answer.fds.len() != 2 {
        return Err(wire::invalid(
            "the login's preparation returned no supervisor",
        ));
    }
    let guard = answer.fds.pop().unwrap();
    let supervisor = answer.fds.pop().unwrap();
    Ok(Prepared {
        supervisor_pid,
        supervisor,
        guard_pid,
        guard,
    })
}

/// How long the login's preparer may show no progress while the machine is
/// free for it.
const PREPARATION_PATIENCE: Duration = Duration::from_secs(20);

/// The preparer child `pid`'s answer on `parent`: it comes when the child
/// answers or ends (its end of the stream closes). A child that does neither
/// is given up once its group was free for [`PREPARATION_PATIENCE`].
fn await_preparation(parent: &mut UnixStream, pid: i32) -> io::Result<wire::Packet> {
    super::free_time::receive(
        parent,
        pid,
        "login.preparation",
        PREPARATION_PATIENCE,
        "the login's preparation",
    )
}

/// The root part of logout: return dedicated cores, end every program of the
/// login (TERM, 750 ms, `cgroup.kill`) and stop its background work, in a
/// child bounded by its own deadline.
fn end_login(account: &policy::Account, deadline: std::time::Instant) -> io::Result<()> {
    // Held on root's test clock (`login.cleanup`), the cleanup's deadlines
    // stand still: a starved guest never ends it, a test's deadline does.
    let held = super::held_clock::Wait::start(super::held_clock::CLEANUP);
    // Every look announces the wait from the first one that sees it held.
    let now = || held.look();
    let mut duty = cleanup::begin(account)?;
    // login bound: a logout's cleanup, after the login ended; one that does
    // not finish is reported, never a login refused.
    let finished = sys::ready_before_on(&duty.pidfd, deadline, now)?;
    if !finished {
        duty.deadline = now().0;
    }
    match duty.poll(now().0)? {
        Some(true) => Ok(()),
        Some(false) => Err(wire::invalid("the login's fixed cleanup failed")),
        None => {
            // Killed at its deadline: reap the exact child before reporting.
            // login bound: reaping a cleanup child already killed.
            let _ = sys::ready_before_on(&duty.pidfd, now().0 + Duration::from_secs(1), now);
            let _ = duty.poll(now().0);
            Err(wire::invalid(
                "fixed login cleanup did not finish before its deadline",
            ))
        }
    }
}

/// Reap the supervisor and guard once they have ended; this opener became
/// their parent when its preparer child ended.
fn reap(prepared: &Prepared, deadline: std::time::Instant) {
    for (pid, fd) in [
        (prepared.supervisor_pid, &prepared.supervisor),
        (prepared.guard_pid, &prepared.guard),
    ] {
        // login bound: reaping an ended login's processes; one left unreaped
        // is the subreaper's to collect.
        if sys::ready_before_on(fd, deadline, super::held_clock::cleanup_look).unwrap_or(false) {
            let _ = sys::wait_child(pid, sys::WNOHANG);
        }
    }
}

/// The PAM child, which holds the login open until its standard input,
/// `gate`, closes. Only its PID: a continuing opener inherits it as its
/// child, never as a handle of the standard library's.
struct Leader {
    pid: i32,
    pidfd: OwnedFd,
    gate: UnixStream,
}
impl Leader {
    fn kill(&self) {
        let _ = sys::send_signal(self.pid, sys::SIGKILL);
    }
    /// Wait for the PAM child to end; whether it ended successfully.
    fn wait(&self) -> io::Result<bool> {
        let mut status = 0;
        loop {
            if unsafe { sys::waitpid(self.pid, &raw mut status, 0) } == self.pid {
                return Ok(status & 0x7f == 0 && (status >> 8) & 0xff == 0);
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }
}

/// Everything this opener holds while it watches a login.
struct Watched {
    leader: Leader,
    prepared: Prepared,
    gate: UnixStream,
    facts: login::Facts,
    return_to: Option<login::ReturnSession>,
    announced: bool,
    core: Option<sys::Rlimit>,
}

/// Re-execute the installed opener in this unit process, leaving it the
/// login's descriptors at the numbers the handoff names. Only an error comes
/// back, with this opener still watching and its descriptors as they were.
fn continue_as_installed(user: &std::ffi::CStr, watched: &Watched) -> io::Error {
    use std::os::unix::process::CommandExt;
    let path = Path::new(EXECUTABLE);
    if let Err(error) = policy::protected(path) {
        return error;
    }
    let Some(core) = watched.core else {
        return wire::invalid("this opener kept no core limit to hand over");
    };
    let fds = [
        watched.leader.pidfd.as_raw_fd(),
        watched.leader.gate.as_raw_fd(),
        watched.prepared.supervisor.as_raw_fd(),
        watched.prepared.guard.as_raw_fd(),
        watched.gate.as_raw_fd(),
    ];
    let state = Continuation {
        numbers: Numbers {
            child: watched.leader.pid,
            supervisor: watched.prepared.supervisor_pid,
            guard: watched.prepared.guard_pid,
            announced: watched.announced,
            core,
            fds,
        },
        login: watched.facts.id.clone(),
        return_to: watched
            .return_to
            .as_ref()
            .map(|session| session.id().to_owned()),
    };
    let mut command = std::process::Command::new(path);
    command
        .arg("--console-login")
        .arg(std::ffi::OsStr::from_bytes(user.to_bytes()))
        .arg(CONTINUE_ARGUMENT)
        .arg(CONTINUE_VERSION)
        .arg(state.encode());
    // The unit's own environment, notification socket included, carries over:
    // systemd keeps supervising this same process as the unit's main one.
    // Exactly the login's descriptors stay open across the exec.
    let mark = |flags: c_int| {
        for fd in fds {
            // SAFETY: F_SETFD on this process's own open descriptors.
            unsafe { sys::fcntl(fd, 2, flags) };
        }
    };
    mark(0);
    // Restore the soft core limit for the installed opener to keep as its own.
    let limit = core;
    if let Err(error) = sys::checked(unsafe { sys::setrlimit(sys::RLIMIT_CORE, &raw const limit) })
    {
        return error;
    }
    let error = command.exec();
    mark(1);
    let none = sys::Rlimit {
        current: 0,
        maximum: core.maximum,
    };
    let _ = sys::checked(unsafe { sys::setrlimit(sys::RLIMIT_CORE, &raw const none) });
    error
}

/// Take a descriptor a predecessor left at `fd`, checking it is a pidfd of
/// exactly `pid`.
fn inherited_pidfd(fd: c_int, pid: i32) -> io::Result<OwnedFd> {
    let pinned = fs::read_to_string(format!("/proc/self/fdinfo/{fd}"))?
        .lines()
        .find_map(|line| line.strip_prefix("Pid:"))
        .and_then(|value| value.trim().parse::<i32>().ok());
    if pinned != Some(pid) {
        return Err(wire::invalid(
            "the predecessor's descriptor pins another process",
        ));
    }
    unsafe { sys::fcntl(fd, 2, 1) };
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}
fn inherited_socket(fd: c_int) -> io::Result<UnixStream> {
    let file = unsafe { File::from_raw_fd(fd) };
    if !file.metadata()?.file_type().is_socket() {
        return Err(wire::invalid("the predecessor's gate is not a socket"));
    }
    unsafe { sys::fcntl(fd, 2, 1) };
    Ok(UnixStream::from(OwnedFd::from(file)))
}

/// Take over the login a predecessor in this unit process watched.
fn carried_over(account: &mut policy::Account, state: &Continuation) -> io::Result<Watched> {
    let numbers = state.numbers;
    let [leader, leader_gate, supervisor, guard, gate] = numbers.fds;
    let leader = Leader {
        pid: numbers.child,
        pidfd: inherited_pidfd(leader, numbers.child)?,
        gate: inherited_socket(leader_gate)?,
    };
    let prepared = Prepared {
        supervisor_pid: numbers.supervisor,
        supervisor: inherited_pidfd(supervisor, numbers.supervisor)?,
        guard_pid: numbers.guard,
        guard: inherited_pidfd(guard, numbers.guard)?,
    };
    let gate = inherited_socket(gate)?;
    let facts = login::continued_login(account, &state.login, numbers.child)?;
    account.adopt(facts.path())?;
    // Logout still returns to the parallel login when it can be named again;
    // the login is never ended because it cannot.
    let return_to = state.return_to.as_deref().and_then(|id| {
        match login::named_return_session(account.uid, id) {
            Ok(session) => Some(session),
            Err(error) => {
                eprintln!(
                    "seeddesk-spawner: logout will not return to the parallel login: {error}"
                );
                None
            }
        }
    });
    Ok(Watched {
        leader,
        prepared,
        gate,
        facts,
        return_to,
        announced: numbers.announced,
        core: Some(numbers.core),
    })
}

pub fn run() -> io::Result<()> {
    if sys::euid() != 0 {
        return Err(wire::invalid("the fixed console opener requires root"));
    }
    let mut signals = handoff_signals()?;
    let mut account = policy::Account::configured()?;
    let arguments: Vec<_> = std::env::args_os().skip(2).collect();
    let started = start(&arguments, account.user.as_bytes())?;
    let mode = super::launch_mode::read().map_err(|error| {
        wire::invalid(&format!(
            "SeedDesk's host launch record could not be verified: {error}. Have an administrator inspect and repair /var/lib/seeddesk/broker-launch-mode-v1 manually. The record must be a root-owned, singly-linked regular file with mode 0644 and protected root-owned parents, containing exactly 'account-v1' followed by one newline, or be missing on a new installation. The administrator determines the host's state; setup never guesses."
        ))
    })?;
    super::display_manager::require_account_mode(mode)?;
    // The supervisor and guard this opener's preparer child starts come back
    // to this opener when that child ends, to be reaped here.
    sys::become_child_subreaper()?;
    let state = match started {
        Start::Continue(state) => state,
        Start::Unit => return open(account, signals),
    };
    match carried_over(&mut account, &state) {
        Ok(mut watched) => {
            let mut scratch = None;
            confine(|confinement| apply(confinement, &mut scratch))?;
            eprintln!(
                "seeddesk-spawner: console_opener_continued login={}",
                watched.facts.id
            );
            watch(&mut account, &mut signals, &mut watched)
        }
        Err(error) => {
            // The login cannot be watched any more: end it as at a failed
            // start, so nothing of it is left without its root part.
            eprintln!(
                "seeddesk-spawner: the installed opener could not take over the login: {error}"
            );
            let _ = sys::send_signal(state.numbers.child, sys::SIGKILL);
            if let Ok(facts) = login::continued_login(&account, &state.login, state.numbers.child) {
                // login bound: cleanup of a login that already failed.
                let deadline = super::held_clock::cleanup_now() + Duration::from_secs(26);
                if account.adopt(facts.path()).is_ok() {
                    let _ = end_login(&account, deadline);
                }
                let _ = login::retire_record(&facts);
            }
            let _ = session::retire_running(&account);
            retire_opener();
            Err(error)
        }
    }
}

/// Open the console login and watch it.
fn open(mut account: policy::Account, mut signals: File) -> io::Result<()> {
    let return_to = login::capture_return_session(account.uid)?;
    super::background::start_best_effort();
    // The PAM child only holds the login open: it waits for this end of its
    // standard input to close.
    let (input, leader_gate) = UnixStream::pair()?;
    let child = sys::host_command("/usr/sbin/runuser")
        .envs([
            ("LANG", "C.UTF-8"),
            ("PATH", "/usr/sbin:/usr/bin:/sbin:/bin"),
            ("XDG_SEAT", "seat0"),
            ("XDG_VTNR", "9"),
            ("XDG_SESSION_TYPE", "wayland"),
            ("XDG_SESSION_CLASS", "user"),
            ("XDG_SESSION_DESKTOP", "SeedDesk"),
            ("XDG_CURRENT_DESKTOP", "SeedDesk"),
            ("DESKTOP_SESSION", "SeedDesk"),
            ("SEEDDESK_ACCOUNT_SESSION_DISPATCHED", "1"),
        ])
        .args([
            "--login",
            "--whitelist-environment",
            "SEEDDESK_ACCOUNT_SESSION_DISPATCHED",
            "--shell",
            "/usr/lib/seeddesk/console-login",
            "--command",
            "account-v1",
            "--",
        ])
        .arg(std::ffi::OsStr::from_bytes(account.user.as_bytes()))
        .stdin(Stdio::from(OwnedFd::from(input)))
        .spawn()?;
    let pid = child.id() as i32;
    // The child stays this process's own; from here on only its PID and
    // pidfd name it, as they do for an opener continuing this login.
    drop(child);
    let leader = Leader {
        pid,
        pidfd: sys::child_pidfd(pid)?,
        gate: leader_gate,
    };
    let mut opened: Option<login::Facts> = None;
    let mut prepared: Option<Prepared> = None;
    let result = (|| {
        let facts = login::await_opened_login(&account, pid, Duration::from_secs(10))?;
        opened = Some(facts.clone());
        let checkout = super::display_manager::checkout(&account)?;
        let (supervisor_gate, gate) = UnixStream::pair()?;
        prepared = Some(prepare(
            &mut account,
            &facts,
            &leader.pidfd,
            &checkout,
            OwnedFd::from(supervisor_gate),
        )?);
        account.adopt(facts.path())?;
        let mut core = None;
        confine(|confinement| apply(confinement, &mut core))?;
        Ok((facts, gate, core))
    })();
    match result {
        Ok((facts, gate, core)) => {
            let mut watched = Watched {
                leader,
                prepared: prepared.unwrap(),
                gate,
                facts,
                return_to: Some(return_to),
                announced: false,
                core,
            };
            watch(&mut account, &mut signals, &mut watched)
        }
        Err(error) => {
            // login bound: cleanup of a start that already failed.
            let deadline = super::held_clock::cleanup_now() + Duration::from_secs(26);
            // Before preparation this opener owns only its PAM child;
            // afterwards it ends the whole login it prepared, never shared
            // units by name.
            leader.kill();
            if let (Some(facts), Some(login_session)) = (&opened, &prepared) {
                if let Err(error) = end_login(&account, deadline) {
                    eprintln!(
                        "seeddesk-spawner: this login's fixed cleanup is incomplete: {error}"
                    );
                }
                reap(login_session, deadline);
                let _ = login::retire_record(facts);
                let _ = session::retire_running(&account);
            }
            let _ = leader.wait();
            if let Err(error) =
                return_to.activate(opened.as_ref().map(|facts| facts.id.as_str()), deadline)
            {
                eprintln!(
                    "seeddesk-spawner: cannot restore the parallel login after launch failure: {error}"
                );
            }
            Err(error)
        }
    }
}

/// What one look at a watched login means for the unit's start, which ends
/// only here or when the opener exits (systemd fails a start whose main
/// process exits before READY=1; the unit sets no start timeout).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Seen {
    /// The PAM child, the supervisor or the guard ended (`ended`, in that
    /// order), or the supervisor closed its gate: the login ends.
    Ended,
    /// The supervisor's first `R`: its broker is ready; READY=1 follows.
    Ready,
    Nothing,
}
fn seen(ended: [bool; 3], gate: Option<&[u8]>, announced: bool) -> Seen {
    if ended.contains(&true) {
        return Seen::Ended;
    }
    match gate {
        Some([]) => Seen::Ended,
        Some(message) if message.contains(&b'R') && !announced => Seen::Ready,
        _ => Seen::Nothing,
    }
}

/// Watch the login until its leader, supervisor or guard ends, then end it
/// and return the seat. A handoff request re-executes the installed opener,
/// which carries on here; one that fails leaves this opener watching.
fn watch(
    account: &mut policy::Account,
    signals: &mut File,
    watched: &mut Watched,
) -> io::Result<()> {
    if let Err(error) = publish_opener() {
        eprintln!(
            "seeddesk-spawner: a package update cannot replace this opener in place: {error}"
        );
    }
    let mut restoration_attempted = false;
    let mut cleanup_deadline = None;
    let result = (|| {
        loop {
            let mut watches = [
                sys::PollFd {
                    fd: watched.leader.pidfd.as_raw_fd(),
                    events: sys::POLLIN,
                    revents: 0,
                },
                sys::PollFd {
                    fd: watched.prepared.supervisor.as_raw_fd(),
                    events: sys::POLLIN,
                    revents: 0,
                },
                sys::PollFd {
                    fd: watched.prepared.guard.as_raw_fd(),
                    events: sys::POLLIN,
                    revents: 0,
                },
                sys::PollFd {
                    fd: watched.gate.as_raw_fd(),
                    events: sys::POLLIN,
                    revents: 0,
                },
                sys::PollFd {
                    fd: signals.as_raw_fd(),
                    events: sys::POLLIN,
                    revents: 0,
                },
            ];
            match sys::poll_ready(&mut watches, -1) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
                Ok(_) => {}
            }
            let ended = [0, 1, 2].map(|index| watches[index].revents != 0);
            if ended[2] && !ended[1] {
                eprintln!("seeddesk-spawner: the session's X11 guard ended; the login ends");
            }
            let mut message = [0u8; 64];
            let gate = if !ended.contains(&true) && watches[3].revents != 0 {
                let read = watched.gate.read(&mut message)?;
                Some(&message[..read])
            } else {
                None
            };
            match seen(ended, gate, watched.announced) {
                Seen::Ended => break,
                Seen::Ready => {
                    super::background::ready()?;
                    watched.announced = true;
                }
                Seen::Nothing => {}
            }
            if watches[4].revents != 0 && take_handoff_request(signals) {
                let error = continue_as_installed(&account.user, watched);
                eprintln!("seeddesk-spawner: this opener keeps watching the login: {error}");
            }
        }
        // Restoration and the login's cleanup share the existing budget;
        // confirming the VT switch adds no further deadline.
        // login bound: a logout's cleanup, after the login ended.
        let deadline = super::held_clock::cleanup_now() + Duration::from_secs(26);
        cleanup_deadline = Some(deadline);
        end_login(account, deadline)?;
        // Closing its standard input lets the PAM child end the login.
        let _ = watched.leader.gate.shutdown(std::net::Shutdown::Both);
        if !watched.leader.wait()? {
            eprintln!("seeddesk-spawner: console account session ended unsuccessfully");
        }
        reap(&watched.prepared, deadline);
        login::retire_record(&watched.facts)?;
        session::retire_running(account)?;
        retire_opener();
        // Logind's controller teardown resets the departing VT's mode,
        // clearing a switch still waiting for its release acknowledgement.
        // Retire that exact login before issuing the one return request.
        restoration_attempted = true;
        if let Some(return_to) = &watched.return_to {
            return_to.activate(Some(watched.facts.id.as_str()), deadline)?;
        }
        Ok(())
    })();
    if result.is_err() {
        // login bound: cleanup of a login that already failed or ended.
        let deadline = cleanup_deadline
            .unwrap_or_else(|| super::held_clock::cleanup_now() + Duration::from_secs(26));
        watched.leader.kill();
        if let Err(error) = end_login(account, deadline) {
            eprintln!("seeddesk-spawner: this login's fixed cleanup is incomplete: {error}");
        }
        reap(&watched.prepared, deadline);
        let _ = login::retire_record(&watched.facts);
        let _ = session::retire_running(account);
        retire_opener();
        let _ = watched.leader.wait();
        if !restoration_attempted
            && let Some(return_to) = &watched.return_to
            && let Err(error) = return_to.activate(Some(watched.facts.id.as_str()), deadline)
        {
            eprintln!(
                "seeddesk-spawner: cannot restore the parallel login after launch failure: {error}"
            );
        }
    }
    result
}
use std::os::unix::ffi::OsStrExt;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_opener_is_confined_in_order_keeping_only_what_ending_the_login_needs() {
        let mut steps = Vec::new();
        confine(|step| {
            steps.push(step);
            Ok(())
        })
        .unwrap();
        assert_eq!(
            steps,
            [
                Confinement::NotDumpable,
                Confinement::NoCoreFile,
                Confinement::NoAmbientCapabilities,
                Confinement::KeepOnly(CAP_KILL),
            ]
        );
        assert_eq!(CAP_KILL, 1 << 5, "CAP_KILL is capability 5");
        // A failed step stops the rest: the login is not left half confined.
        let mut reached = Vec::new();
        let error = confine(|step| {
            reached.push(step);
            if step == Confinement::NoCoreFile {
                Err(io::Error::other("refused"))
            } else {
                Ok(())
            }
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "refused");
        assert_eq!(reached, [Confinement::NotDumpable, Confinement::NoCoreFile]);
    }

    #[test]
    fn dropping_core_files_keeps_the_hard_limit_and_the_soft_one_to_hand_over() {
        // In a forked child: the step changes this process's own limit.
        let pid = unsafe { sys::fork() };
        assert!(pid >= 0);
        if pid == 0 {
            let mut core = None;
            let before = sys::limit(sys::RLIMIT_CORE).ok();
            let applied = apply(Confinement::NoCoreFile, &mut core).is_ok();
            let after = sys::limit(sys::RLIMIT_CORE).ok();
            let ok = applied
                && after.is_some_and(|after| {
                    after.current == 0 && Some(after.maximum) == before.map(|limit| limit.maximum)
                })
                && core == before;
            unsafe { sys::_exit(i32::from(!ok)) }
        }
        assert_eq!(sys::wait_child(pid, 0).unwrap(), Some(0));
    }

    #[test]
    fn every_way_out_of_a_watched_login_ends_the_units_start() {
        // The start ends with READY=1 or with the opener's exit: no start
        // timeout stands behind a broker that is slow on a busy machine, so
        // every end the opener can see must end the watch.
        for index in 0..3 {
            let mut ended = [false; 3];
            ended[index] = true;
            assert_eq!(seen(ended, None, false), Seen::Ended, "process {index}");
            assert_eq!(
                seen(ended, Some(b"R"), false),
                Seen::Ended,
                "process {index}"
            );
        }
        assert_eq!(seen([false; 3], Some(b""), false), Seen::Ended);
        assert_eq!(seen([false; 3], Some(b""), true), Seen::Ended);
        assert_eq!(seen([false; 3], Some(b"R"), false), Seen::Ready);
        assert_eq!(seen([false; 3], Some(b"R"), true), Seen::Nothing);
        assert_eq!(seen([false; 3], Some(b"x"), false), Seen::Nothing);
        assert_eq!(seen([false; 3], None, false), Seen::Nothing);
    }

    #[test]
    fn the_login_units_start_ends_on_events_never_on_a_clock() {
        // Seen twice on busy guests: systemd ended the login thirty seconds after its start while its broker,
        // held back by a busy guest, was two to fourteen seconds from ready.
        let unit = include_str!("../package/console/seeddesk-login@.service");
        let bounds: Vec<&str> = unit
            .lines()
            .filter(|line| line.starts_with("TimeoutStartSec=") || line.starts_with("TimeoutSec="))
            .collect();
        assert_eq!(bounds, ["TimeoutStartSec=infinity"]);
        assert!(unit.lines().any(|line| line == "Type=notify"));
    }

    #[test]
    fn the_display_manager_preparers_start_ends_on_events_never_on_a_clock() {
        // The owner's own route: the preparer forks the supervisor, prepares
        // its mount namespace and waits for its exec; a busy machine makes
        // that slow, never wrong.
        let unit = include_str!("../package/spawner/system-seeddesk-login-preparer@.service");
        let bounds: Vec<&str> = unit
            .lines()
            .filter(|line| line.starts_with("TimeoutStartSec=") || line.starts_with("TimeoutSec="))
            .collect();
        assert_eq!(bounds, ["TimeoutStartSec=infinity"]);
    }

    #[test]
    fn the_login_unit_starts_no_service_of_its_own() {
        let unit = include_str!("../package/console/seeddesk-login@.service");
        assert!(!unit.contains("seeddesk-background-work.service"));
        assert!(!unit.contains("seeddesk-spawner.s"));
    }

    fn continuation() -> Continuation {
        Continuation {
            numbers: Numbers {
                child: 4100,
                supervisor: 4200,
                guard: 4300,
                announced: true,
                core: sys::Rlimit {
                    current: 0,
                    maximum: u64::MAX,
                },
                fds: [3, 4, 9, 12, 7],
            },
            login: "c11".into(),
            return_to: Some("c10".into()),
        }
    }

    #[test]
    fn only_the_installed_account_and_an_exact_handoff_start_an_opener() {
        let words = |list: &[&str]| {
            list.iter()
                .map(std::ffi::OsString::from)
                .collect::<Vec<_>>()
        };
        assert_eq!(start(&words(&["alice"]), b"alice").unwrap(), Start::Unit);
        let state = continuation().encode();
        assert_eq!(
            start(
                &words(&["alice", CONTINUE_ARGUMENT, "v1", &state]),
                b"alice"
            )
            .unwrap(),
            Start::Continue(continuation())
        );
        let mut without_return = continuation();
        without_return.return_to = None;
        assert_eq!(
            Continuation::parse(without_return.encode().as_bytes()).unwrap(),
            without_return
        );
        for refused in [
            &[][..],
            &["bob"][..],
            &["alice", "payload"][..],
            &["alice", "--return-to", "c4"][..],
            &["alice", CONTINUE_ARGUMENT, "v1"][..],
            &["alice", CONTINUE_ARGUMENT, "v2", &state][..],
            &["bob", CONTINUE_ARGUMENT, "v1", &state][..],
        ] {
            assert!(start(&words(refused), b"alice").is_err(), "{refused:?}");
        }
        for bad_state in [
            "1,2,3",
            "4100,4200,4300,1,0,9,3,4,5,6,7,c11,../c10",
            "1,4200,4300,1,0,9,3,4,5,6,7,c11,-",
            "4100,4200,4300,2,0,9,3,4,5,6,7,c11,-",
            "4100,4200,4300,1,0,9,2,4,5,6,7,c11,-",
            "4100,4200,4300,1,0,9,3,4,5,6,3,c11,-",
            "4100,4200,4300,1,0,9,3,4,5,6,7,c11,-,extra",
        ] {
            assert!(
                start(
                    &words(&["alice", CONTINUE_ARGUMENT, "v1", bad_state]),
                    b"alice"
                )
                .is_err(),
                "{bad_state}"
            );
        }
    }

    #[test]
    fn only_an_opener_that_states_this_handoff_is_asked_to_continue() {
        assert_eq!(recorded_opener("1\n4100\n77\nv1\n"), Some((4100, 77)));
        assert_eq!(recorded_opener("1\n4100\n77\nv2\nv1\n"), Some((4100, 77)));
        for refused in [
            "",
            "1\n4100\n77\n",
            "1\n4100\n77\nv2\n",
            "2\n4100\n77\nv1\n",
            "1\n1\n77\nv1\n",
            "1\nx\n77\nv1\n",
        ] {
            assert_eq!(recorded_opener(refused), None, "{refused:?}");
        }
        assert!(opener_unit(
            "0::/system.slice/system-seeddesk\\x2dlogin.slice/seeddesk-login@someone.service\n"
        ));
        for refused in [
            "0::/user.slice/user-1000.slice/session-c11.scope\n",
            "0::/system.slice/seeddesk-login-preparer@1.service\n",
            "0::/system.slice/system-seeddesk\\x2dlogin.slice/seeddesk-login@someone.service/inner\n",
            "",
        ] {
            assert!(!opener_unit(refused), "{refused:?}");
        }
    }

    #[test]
    fn a_handoff_request_is_taken_once_and_never_ends_the_process() {
        // In a forked child: the request changes this process's signal mask.
        let pid = unsafe { sys::fork() };
        assert!(pid >= 0);
        if pid == 0 {
            let ok = (|| -> io::Result<bool> {
                let mut signals = handoff_signals()?;
                let idle = !take_handoff_request(&mut signals);
                unsafe { sys::kill(std::process::id() as i32, HANDOFF_SIGNAL) };
                let taken = take_handoff_request(&mut signals);
                Ok(idle && taken && !take_handoff_request(&mut signals))
            })()
            .unwrap_or(false);
            unsafe { sys::_exit(i32::from(!ok)) }
        }
        let mut status = 0;
        assert_eq!(unsafe { sys::waitpid(pid, &raw mut status, 0) }, pid);
        assert_eq!(status, 0, "the request ended the process or was lost");
    }
}
