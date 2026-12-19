//! The login's session supervisor: one broker at a time, born as the account
//! in the login's broker group, with authenticated readiness, pidfd exit
//! supervision, Restart and locked recovery inside the same login.
use super::free_time::{self, Elapsed, FreeTime};
use anyhow::{ensure, Context, Result};
use seeddesk::{
    locations::{self, RuntimeLocations},
    login_session::{self, LoginSession},
    spawner::{self, ManagedChild},
};
use std::{
    fs, io,
    os::fd::{AsFd, AsRawFd, OwnedFd},
    os::unix::net::UnixDatagram,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    thread::JoinHandle,
    time::Duration,
};

const WATCH: seeddesk::clock::Watchdog =
    seeddesk::clock::Watchdog::named("account_broker.supervision");
/// Real-time watchdog for the short `SIGTERM` grace before `cgroup.kill`:
/// escalating to `cgroup.kill` ends nothing in failure, so holding `WATCH` on
/// root's test clock must never freeze it and prevent `cgroup.kill`.
const CLEANUP_GRACE_WATCH: seeddesk::clock::Watchdog =
    seeddesk::clock::Watchdog::named("account_broker.cleanup_grace");
const READY_TIMEOUT: Duration = Duration::from_secs(20);
const WATCHDOG_TIMEOUT: Duration = Duration::from_secs(30);

/// The busy reading the supervision is judged with: none while root's test
/// clock holds [`WATCH`] (`seeddesk::clock::held`), so a test's move counts in
/// full however busy the guest is; otherwise the group's and the machine's.
fn judged(held: bool, reading: Option<free_time::Busy>) -> Option<free_time::Busy> {
    if held {
        None
    } else {
        reading
    }
}

/// How long the supervisor sleeps before it looks again while root's test
/// clock holds it and stands still, unless a move wakes it first.
const STANDING_LOOK: Duration = Duration::from_secs(1);

/// The supervisor's next look: at least [`STANDING_LOOK`] away while its
/// held clock `stood` since the last look, never a near-spin on what is left.
fn standing_look(next: Option<Duration>, stood: bool) -> Option<Duration> {
    next.map(|next| if stood { next.max(STANDING_LOOK) } else { next })
}

/// The supervisor clears its registration once its broker exited. Keep the
/// supervised child's identity when asking the trial about rollback.
pub(crate) fn restart_trial_exit_token(supervised_token: u64) -> u64 {
    supervised_token
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pulse {
    Ready,
    Watchdog,
    Logout,
    Stopped { nonce: u64, locked: bool },
}
/// How long a broker that was told to end (SIGABRT for its report, SIGTERM
/// at a login's end) has before SIGKILL.
const ABORT_GRACE: Duration = Duration::from_secs(2);
const GUARD_END_GRACE: Duration = Duration::from_secs(5);

/// One broker's deadlines: its readiness, then its watchdog, and the grace
/// of an end it was asked for. Each is measured on the clock [`Self::measure`]
/// and [`Self::escalation`] name, from the broker's start.
#[derive(Debug)]
struct Supervision {
    deadline: Duration,
    ready: bool,
    watchdog: Duration,
    /// When SIGKILL follows the signal that asked the broker to end.
    kill_at: Option<Duration>,
    killed: bool,
}
impl Supervision {
    fn new(watchdog: Duration) -> Self {
        Self {
            deadline: READY_TIMEOUT,
            ready: false,
            watchdog,
            kill_at: None,
            killed: false,
        }
    }
    /// Measures readiness and watchdog on group free time so host contention never kills a slow
    /// broker, while a hung or spinning one still hits [`READY_TIMEOUT`] or [`WATCHDOG_TIMEOUT`].
    fn measure(&self, elapsed: Elapsed) -> Duration {
        elapsed.free
    }
    /// The reading an end's grace is measured on: free time, so a broker
    /// writing its report on a busy machine is not killed halfway.
    fn escalation(&self, elapsed: Elapsed) -> Duration {
        elapsed.free
    }
    fn receive(&mut self, elapsed: Elapsed, pulse: Pulse) -> bool {
        if self.expired(elapsed) {
            return false;
        }
        match pulse {
            Pulse::Ready if !self.ready => {
                self.ready = true;
                self.deadline = self.measure(elapsed) + self.watchdog;
            }
            Pulse::Watchdog if self.ready => self.deadline = self.measure(elapsed) + self.watchdog,
            _ => return false,
        }
        true
    }
    fn expired(&self, elapsed: Elapsed) -> bool {
        self.measure(elapsed) >= self.deadline
    }
    /// The broker was asked to end; SIGKILL follows `grace` later.
    fn ending(&mut self, elapsed: Elapsed, grace: Duration) {
        self.kill_at = Some(self.escalation(elapsed) + grace);
    }
    fn is_ending(&self) -> bool {
        self.kill_at.is_some()
    }
    /// Whether SIGKILL is due now; true once.
    fn kill_due(&mut self, elapsed: Elapsed) -> bool {
        let due = !self.killed
            && self
                .kill_at
                .is_some_and(|at| self.escalation(elapsed) >= at);
        self.killed |= due;
        due
    }
    /// The wall time after which a deadline of this broker can at the
    /// earliest have passed: free time never runs faster than the wall.
    fn next_look(&self, elapsed: Elapsed, watching: bool) -> Option<Duration> {
        let deadline = watching.then(|| self.deadline.saturating_sub(self.measure(elapsed)));
        let kill = (!self.killed)
            .then_some(self.kill_at)
            .flatten()
            .map(|at| at.saturating_sub(self.escalation(elapsed)));
        deadline.into_iter().chain(kill).min()
    }
}

struct Notification {
    socket: UnixDatagram,
    path: PathBuf,
}
impl Notification {
    fn open(directory: &Path) -> Result<Self> {
        let path = directory.join(format!("broker-notify-{}", uuid::Uuid::new_v4().simple()));
        let socket = UnixDatagram::bind(&path)?;
        socket.set_nonblocking(true)?;
        let enabled = 1i32;
        ensure!(
            unsafe {
                libc::setsockopt(
                    socket.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_PASSCRED,
                    (&raw const enabled).cast(),
                    std::mem::size_of_val(&enabled) as _,
                )
            } == 0,
            "enable broker notification credentials: {}",
            io::Error::last_os_error()
        );
        Ok(Self { socket, path })
    }
    fn receive(&self, pid: u32, uid: u32) -> Result<Option<Vec<Pulse>>> {
        let mut bytes = [0u8; 4096];
        // Aligned storage, bounded to one kernel credentials record.
        let mut ancillary = [0usize; 16];
        let mut vector = libc::iovec {
            iov_base: bytes.as_mut_ptr().cast(),
            iov_len: bytes.len(),
        };
        let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
        message.msg_iov = &raw mut vector;
        message.msg_iovlen = 1;
        message.msg_control = ancillary.as_mut_ptr().cast();
        message.msg_controllen = std::mem::size_of_val(&ancillary);
        let size = unsafe {
            libc::recvmsg(
                self.socket.as_raw_fd(),
                &raw mut message,
                libc::MSG_DONTWAIT | libc::MSG_CMSG_CLOEXEC,
            )
        };
        if size < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::WouldBlock {
                return Ok(None);
            }
            return Err(error.into());
        }
        let mut authenticated = false;
        unsafe {
            let mut header = libc::CMSG_FIRSTHDR(&message);
            while !header.is_null() {
                if (*header).cmsg_level == libc::SOL_SOCKET
                    && (*header).cmsg_type == libc::SCM_CREDENTIALS
                    && (*header).cmsg_len
                        == libc::CMSG_LEN(std::mem::size_of::<libc::ucred>() as _) as usize
                {
                    let credential =
                        std::ptr::read_unaligned(libc::CMSG_DATA(header).cast::<libc::ucred>());
                    authenticated = credential.pid == pid as i32 && credential.uid == uid;
                }
                if (*header).cmsg_level == libc::SOL_SOCKET
                    && (*header).cmsg_type == libc::SCM_RIGHTS
                {
                    let count = (*header)
                        .cmsg_len
                        .saturating_sub(libc::CMSG_LEN(0) as usize)
                        / std::mem::size_of::<i32>();
                    for index in 0..count {
                        libc::close(std::ptr::read_unaligned(
                            libc::CMSG_DATA(header).cast::<i32>().add(index),
                        ));
                    }
                }
                header = libc::CMSG_NXTHDR(&message, header);
            }
        }
        if message.msg_flags & (libc::MSG_TRUNC | libc::MSG_CTRUNC) != 0 {
            return Ok(Some(vec![]));
        }
        Ok(Some(if authenticated {
            pulses(&bytes[..size as usize])
        } else {
            vec![]
        }))
    }
}
impl Drop for Notification {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}
fn pulses(bytes: &[u8]) -> Vec<Pulse> {
    if bytes == b"STOPPING=1\nSEEDDESK_LOGOUT=1" {
        return vec![Pulse::Logout];
    }
    let mut result: Vec<_> = bytes
        .split(|b| *b == b'\n')
        .filter_map(|line| match line {
            b"READY=1" => Some(Pulse::Ready),
            b"WATCHDOG=1" => Some(Pulse::Watchdog),
            _ => None,
        })
        .collect();
    // A final state is accepted only as a whole, unambiguous message. A
    // watchdog packet or an arbitrary STATUS line cannot turn into one.
    if let Ok(message) = std::str::from_utf8(bytes) {
        let fields: Vec<_> = message.lines().collect();
        if fields.len() == 3 && fields[0] == "STOPPING=1" {
            if let (Some(nonce), Some(locked)) = (
                fields[1]
                    .strip_prefix("SEEDDESK_RESTART_NONCE=")
                    .and_then(|n| n.parse::<u64>().ok())
                    .filter(|n| *n > 0),
                fields[2]
                    .strip_prefix("SEEDDESK_LOCKED=")
                    .and_then(|v| match v {
                        "0" => Some(false),
                        "1" => Some(true),
                        _ => None,
                    }),
            ) {
                result.push(Pulse::Stopped { nonce, locked });
            }
        }
    }
    result
}
#[derive(Debug, PartialEq, Eq)]
enum ExitDuty {
    Logout,
    Recover { locked: bool },
}
fn exit_report_required(duty: &ExitDuty, orderly_restart: bool) -> bool {
    *duty != ExitDuty::Logout && !orderly_restart
}
fn orderly_restart(
    success: bool,
    failed: bool,
    restart: Option<u64>,
    stopped: Option<(u64, bool)>,
) -> bool {
    success
        && !failed
        && restart.is_some_and(|nonce| stopped.is_some_and(|(observed, _)| observed == nonce))
}
fn exit_duty(
    success: bool,
    failed: bool,
    restart: Option<u64>,
    stopped: Option<(u64, bool)>,
    logout: bool,
) -> ExitDuty {
    if success && !failed && logout {
        return ExitDuty::Logout;
    }
    match (success, failed, restart, stopped) {
        (true, false, Some(expected), Some((observed, locked))) if expected == observed => {
            ExitDuty::Recover { locked }
        }
        (_, _, Some(_), _) => ExitDuty::Recover { locked: true },
        _ => ExitDuty::Recover { locked: true },
    }
}

const FAILURE_WINDOW: Duration = Duration::from_secs(120);
const MAX_FAILURES: usize = 3;
#[derive(Default)]
struct RecoveryPolicy {
    failures: std::collections::VecDeque<Duration>,
    failed_starts: usize,
}
impl RecoveryPolicy {
    fn reached_readiness(&mut self) {
        self.failed_starts = 0;
    }
    fn failure(&mut self, elapsed: Duration, reached_ready: bool) -> Option<Duration> {
        while self
            .failures
            .front()
            .is_some_and(|time| elapsed.saturating_sub(*time) >= FAILURE_WINDOW)
        {
            self.failures.pop_front();
        }
        self.failures.push_back(elapsed);
        self.failed_starts = if reached_ready {
            0
        } else {
            self.failed_starts + 1
        };
        if self.failures.len() >= MAX_FAILURES || self.failed_starts >= MAX_FAILURES {
            None
        } else {
            Some(if self.failures.len() == 1 {
                Duration::from_millis(250)
            } else {
                Duration::from_secs(1)
            })
        }
    }
}
fn write_recovery_notice(layout: &RuntimeLocations, reason: &str) {
    let notice = serde_json::json!({"schema":1,"id":uuid::Uuid::new_v4().simple().to_string(),"reason":reason});
    if let Err(error) = serde_json::to_vec(&notice)
        .map_err(anyhow::Error::from)
        .and_then(|bytes| {
            seeddesk::runtime_installation::write_private_file(
                layout
                    .resolve(locations::STATE_DIRECTORY)
                    .join(locations::ACCOUNT_RECOVERY_NOTICE_NAME),
                bytes,
            )
        })
    {
        eprintln!("seeddesk: could not retain the next session's recovery notice: {error:#}");
    }
}
/// Only blame full disk on BROKER_EXIT_NO_ROOM; checking free space here misdiagnoses crash loops
/// on CoW filesystems.
fn recovery_stopped_reason(status: std::process::ExitStatus) -> &'static str {
    if status.code() == Some(seeddesk::BROKER_EXIT_NO_ROOM) {
        "SeedDesk could not start because the disk that holds your home folder is full. Free some room from another session or a text console, then log in again."
    } else {
        "SeedDesk stopped after repeated desktop failures. Recovery was stopped so you can return to the host session. Repair or replace the installed build before starting SeedDesk again."
    }
}
fn recovery_stopped(layout: &RuntimeLocations, status: std::process::ExitStatus) {
    let reason = recovery_stopped_reason(status);
    eprintln!(
        "seeddesk: {reason} (three failures within two minutes, or three starts without readiness)"
    );
    write_recovery_notice(layout, reason);
}
fn cleanup_stopped(layout: &RuntimeLocations, error: &RecoverProgramsError) {
    let reason = "SeedDesk stopped because programs from the previous desktop did not finish exiting. No replacement desktop was started so you can return to the host session cleanly.";
    eprintln!("seeddesk: {reason} ({error})");
    write_recovery_notice(layout, reason);
}
// Only the account holder's fault twin reads this bounded fixture input.
// Production launches do not open it, even when it is malformed or hostile.
#[cfg(not(feature = "fault-injection"))]
fn apply_fault_launch_settings(_: &mut Command, _: &RuntimeLocations) -> Result<()> {
    Ok(())
}

#[cfg(feature = "fault-injection")]
fn apply_fault_launch_settings(command: &mut Command, layout: &RuntimeLocations) -> Result<()> {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    ensure!(
        unsafe { libc::geteuid() } != 0,
        "fault launch settings are account-only"
    );
    let path = layout
        .resolve(locations::PRIVATE_ROOT)
        .join("vm-launch-settings.json");
    let input = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(&path)
    {
        Ok(input) => input,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).context("open account fault launch settings"),
    };
    let metadata = input.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.nlink() == 1
            && metadata.mode() & 0o7777 == 0o600
            && metadata.len() <= 4096,
        "account fault launch settings must be a private bounded regular file"
    );
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Settings {
        fault: Option<String>,
        power_bus: Option<String>,
    }
    let mut bytes = Vec::new();
    input.take(4097).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= 4096,
        "account fault launch settings exceed their bound"
    );
    let settings: Settings = serde_json::from_slice(&bytes)?;
    if let Some(fault) = settings.fault {
        ensure!(
            !fault.is_empty()
                && fault.len() <= 128
                && fault
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'),
            "invalid account fixture fault"
        );
        command.env("SEEDDESK_FAULT", fault);
    }
    if let Some(bus) = settings.power_bus {
        ensure!(
            bus.len() <= 256
                && bus.starts_with("/var/tmp/seeddesk-power-fixture-")
                && bus.ends_with("/bus")
                && bus
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"/-_".contains(&byte))
                && !bus.contains(".."),
            "invalid account fixture power bus"
        );
        command.env("SEEDDESK_TEST_POWER_BUS", bus);
    }
    Ok(())
}

fn recovery_permitted(login: &LoginSession, uid: u32) -> bool {
    match login.broker_recovery_allowed(uid) {
        Ok(true) => true,
        Ok(false) => {
            eprintln!("seeddesk: the host is ending or no longer permits broker recovery; no replacement will start");
            false
        }
        Err(error) => {
            eprintln!("seeddesk: cannot verify this login for broker recovery: {error:#}; no replacement will start");
            false
        }
    }
}

/// Sole broker command builder: empties `active-applications/` and `generation-snapshots/`
/// (including sealed snapshots) without failing launch so nothing from an earlier broker remains.
/// Called only after prior broker/application cgroups (or previous login programs) are confirmed
/// empty.
#[allow(clippy::too_many_arguments)]
fn empty_program_folders_and_build_broker_command(
    layout: &RuntimeLocations,
    identity: &super::identity::SessionIdentity,
    login: &LoginSession,
    notify: &Path,
    locked: bool,
    invocation: &str,
    project: &Path,
    log_filter: Option<&str>,
) -> Result<Command> {
    let rust_log = match log_filter {
        Some(filter) => {
            seeddesk::session_supervisor::validate_log_filter(filter)
                .context("invalid ephemeral broker log_filter")?;
            filter
        }
        None => seeddesk::session_supervisor::DEFAULT_BROKER_LOG_FILTER,
    };
    empty_managed_folders(
        &layout.resolve(locations::ACTIVE_APPLICATIONS_DIRECTORY),
        &layout.resolve(locations::GENERATION_SNAPSHOTS_DIRECTORY),
    );
    let mut command = Command::new(layout.resolve(locations::BROKER_PATH));
    command
        .env_clear()
        .current_dir(&identity.home)
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("LANG", "C.UTF-8")
        .env("HOME", &identity.home)
        .env("USER", &identity.user)
        .env("LOGNAME", &identity.user)
        .env("LIBSEAT_BACKEND", "logind")
        .env("XDG_RUNTIME_DIR", layout.xdg_runtime_directory())
        .env("XDG_SESSION_TYPE", "wayland")
        .env("XDG_SESSION_ID", &login.id)
        .env("SEEDDESK_RUNTIME_LAYOUT", "account-v1")
        .env("RUST_BACKTRACE", "full")
        .env("RUST_LOG", rust_log)
        .env("SEEDDESK_RUN_ID", super::service::new_run_id())
        .env("INVOCATION_ID", invocation)
        .env("SEEDDESK_SESSION_USER", &identity.user)
        .env("SEEDDESK_SESSION_UID", identity.uid.to_string())
        .env("SEEDDESK_SESSION_GID", identity.gid.to_string())
        .env("SEEDDESK_SESSION_HOME", &identity.home)
        .env(login_session::LOGIN_SESSION_ID_ENV, &login.id)
        .env(
            login_session::LOGIN_SESSION_LEADER_ENV,
            login.leader.to_string(),
        )
        .env(
            login_session::LOGIN_SESSION_LEADER_START_ENV,
            login.leader_start_ticks.to_string(),
        )
        .env(login_session::SESSION_VT_ENV, login.vt.to_string())
        .env("NOTIFY_SOCKET", notify)
        .env("WATCHDOG_USEC", WATCHDOG_TIMEOUT.as_micros().to_string())
        .env("SEEDDESK_RECOVERY_LOCKED", if locked { "1" } else { "0" })
        .env("SEEDDESK_PROJECT_ROOT", project);
    if let Some(seat) = &login.greeter_seat {
        command.env(login_session::DISPLAY_MANAGER_SEAT_ENV, seat);
    }
    for (key, path) in [
        ("SEEDDESK_DESKTOP_WORKER", locations::DESKTOP_WORKER_PATH),
        ("SEEDDESK_XWAYLAND", locations::X_SERVER_PATH),
        (
            "SEEDDESK_APPLICATIONS",
            locations::INITIAL_APPLICATIONS_DIRECTORY,
        ),
        (
            "SEEDDESK_ACTIVE_APPLICATIONS",
            locations::ACTIVE_APPLICATIONS_DIRECTORY,
        ),
        (
            "SEEDDESK_GENERATION_SNAPSHOTS",
            locations::GENERATION_SNAPSHOTS_DIRECTORY,
        ),
        (
            "SEEDDESK_GENERATION_CATALOG",
            locations::GENERATION_CATALOG_DIRECTORY,
        ),
        (
            "SEEDDESK_CANONICAL_GENERATION",
            locations::CANONICAL_GENERATION_PATH,
        ),
        (
            "SEEDDESK_GENERATION_CONTROL",
            locations::GENERATION_CONTROL_PATH,
        ),
        ("SEEDDESK_DESKTOP_STATE", locations::DESKTOP_STATE_PATH),
        ("SEEDDESK_PERFORMANCE", locations::PERFORMANCE_DIRECTORY),
        ("SEEDDESK_LOGIN_SESSION", locations::LOGIN_SESSION_PATH),
    ] {
        command.env(key, layout.resolve(path));
    }
    apply_fault_launch_settings(&mut command, layout)?;
    Ok(command)
}

/// Routes holder, broker, and child output to the desktop journal identity because display managers
/// otherwise write to a session log or nowhere, hiding panics/backtraces from `make logs` and crash
/// reports.
/// Keeps the display manager's streams if no journal is available.
fn route_output_to_journal() {
    if let Err(error) = seeddesk::diagnostics::file_output_in_journal() {
        eprintln!("seeddesk: output stays with the display manager; the journal stream could not take it: {error}");
    }
}

/// Display-manager session entrypoint: asks root's one-shot preparer to set up the login and start
/// the supervisor, holds the login open until it exits, and ends any remaining desktop programs
/// before the DM closes the login.
pub(crate) fn hold_display_manager_login() -> Result<()> {
    // Save the display manager's stderr before journal redirection so greeter-return failures stay
    // visible in its session log.
    let display_manager = original_error_stream();
    route_output_to_journal();
    let result = display_manager_login();
    if let Err(error) = &result {
        report_failed_login(display_manager, error);
    }
    result
}

fn display_manager_login() -> Result<()> {
    ensure!(spawner::installed(), "SeedDesk's display-manager bridge is not installed. Run sudo make run-fast before activating account mode.");
    // Before asking root anything: a host part that no longer serves this
    // build's login contract would refuse, so start a build it serves.
    let served = spawner::served_login_contracts().ok();
    if let Some(served) = &served {
        if !spawner::speaks_login_contract(served) {
            let layout = RuntimeLocations::for_uid(unsafe { libc::geteuid() })?;
            let project = recorded_checkout(&layout)?;
            let Err(error) = start_a_build_speaking(&layout, &project, served, false);
            return Err(error);
        }
    }
    // The validated DM seat is an unprivileged unlock/switch-user destination,
    // never origin evidence for the root preparation decision.
    let seat = greeter_seat_in(
        &std::env::var("XDG_SEAT_PATH")
            .map(|seat| format!("XDG_SEAT_PATH={seat}\0").into_bytes())
            .unwrap_or_default(),
    );
    let (_checkout, supervisor) =
        spawner::adopt_display_manager_login(seat.as_deref(), served.as_deref().unwrap_or(&[]))
            .context("SeedDesk could not prepare this display-manager login")?;
    loop {
        let mut watch = libc::pollfd {
            fd: supervisor.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        if unsafe { libc::poll(&raw mut watch, 1, -1) } >= 0 {
            break;
        }
        if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return Err(io::Error::last_os_error()).context("wait for this login's supervisor");
        }
    }
    let scope = seeddesk::session_supervisor::recorded_login_scope()?;
    if let Err(error) = end_programs(&scope.join("seeddesk"), Duration::from_secs(5)) {
        eprintln!("seeddesk: could not confirm all desktop programs ended at logout: {error}");
    }
    let stopped = Command::new("/usr/bin/systemctl")
        .args(["stop", "--no-block", "seeddesk-background-work.service"])
        .status();
    if !stopped.is_ok_and(|status| status.success()) {
        eprintln!("seeddesk: this login's background work could not be stopped");
    }
    Ok(())
}

fn prepare_login_activation<T>(
    console: bool,
    verify: impl FnOnce() -> Result<T>,
    activate: impl FnOnce() -> Result<()>,
) -> Result<T> {
    let verified = verify()?;
    if console {
        activate()?;
    }
    Ok(verified)
}

#[derive(Debug)]
enum GroupCleanupError {
    Inspect { group: PathBuf, source: io::Error },
    NotDirectory { group: PathBuf },
    StillPopulated { group: PathBuf },
    End { group: PathBuf, source: io::Error },
}

impl std::fmt::Display for GroupCleanupError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Inspect { group, source } => {
                write!(formatter, "could not inspect {}: {source}", group.display())
            }
            Self::NotDirectory { group } => {
                write!(
                    formatter,
                    "{} is not a control group directory",
                    group.display()
                )
            }
            Self::StillPopulated { group } => {
                write!(formatter, "{} did not empty in time", group.display())
            }
            Self::End { group, source } => {
                write!(formatter, "could not end {}: {source}", group.display())
            }
        }
    }
}

impl std::error::Error for GroupCleanupError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Inspect { source, .. } | Self::End { source, .. } => Some(source),
            Self::NotDirectory { .. } | Self::StillPopulated { .. } => None,
        }
    }
}

#[derive(Debug)]
struct RecoverProgramsError {
    failures: Vec<GroupCleanupError>,
}

impl std::fmt::Display for RecoverProgramsError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (index, failure) in self.failures.iter().enumerate() {
            if index > 0 {
                formatter.write_str("; ")?;
            }
            write!(formatter, "{failure}")?;
        }
        Ok(())
    }
}

impl std::error::Error for RecoverProgramsError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GroupPresence {
    Directory,
    Absent,
}

fn inspect_group(group: &Path) -> std::result::Result<GroupPresence, GroupCleanupError> {
    match fs::symlink_metadata(group) {
        Ok(metadata) if metadata.is_dir() => Ok(GroupPresence::Directory),
        Ok(_) => Err(GroupCleanupError::NotDirectory {
            group: group.to_path_buf(),
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(GroupPresence::Absent),
        Err(error) => Err(GroupCleanupError::Inspect {
            group: group.to_path_buf(),
            source: error,
        }),
    }
}

fn end_programs_with(
    group: &Path,
    signal_members: impl FnOnce(&Path),
    wait_empty: impl FnOnce(&Path) -> io::Result<bool>,
    kill_group: impl FnOnce(&Path) -> io::Result<bool>,
) -> std::result::Result<(), GroupCleanupError> {
    if inspect_group(group)? == GroupPresence::Absent {
        return Ok(());
    }
    signal_members(group);
    match wait_empty(group) {
        Ok(true) => return Ok(()),
        Ok(false) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if inspect_group(group)? == GroupPresence::Absent {
                return Ok(());
            }
        }
        Err(_) => {}
    }
    match kill_group(group) {
        Ok(true) => Ok(()),
        Ok(false) => {
            let error = GroupCleanupError::StillPopulated {
                group: group.to_path_buf(),
            };
            eprintln!("seeddesk: {error}");
            Err(error)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if inspect_group(group)? == GroupPresence::Absent {
                Ok(())
            } else {
                let error = GroupCleanupError::End {
                    group: group.to_path_buf(),
                    source: error,
                };
                eprintln!("seeddesk: {error}");
                Err(error)
            }
        }
        Err(error) => {
            let error = GroupCleanupError::End {
                group: group.to_path_buf(),
                source: error,
            };
            eprintln!("seeddesk: {error}");
            Err(error)
        }
    }
}

/// Stops a delegated cgroup via TERM, short grace, then `cgroup.kill` within `bound`.
/// Succeeds only on positive confirmation of an empty (`populated 0`) or absent cgroup.
fn end_programs(group: &Path, bound: Duration) -> std::result::Result<(), GroupCleanupError> {
    end_programs_with(
        group,
        |group| {
            for pid in group_members(group) {
                if let Ok(Some(process)) = seeddesk_wait::Process::pin(pid) {
                    let _ = signal(&process, libc::SIGTERM);
                }
            }
        },
        |group| {
            // login bound: ending the programs of a login or broker that already
            // ended; what outlives the grace is killed, never a start refused.
            let grace = CLEANUP_GRACE_WATCH.deadline(Duration::from_millis(750));
            seeddesk::launches::wait_empty(group, &CLEANUP_GRACE_WATCH.until(grace))
        },
        |group| {
            let _held = seeddesk::clock::held::HeldWait::start(WATCH.name());
            // login bound: as the grace above.
            let deadline = WATCH.deadline(bound);
            seeddesk::launches::kill_group(group, &WATCH.until(deadline))
        },
    )
}

fn group_members(group: &Path) -> Vec<u32> {
    let mut pending = vec![group.to_path_buf()];
    let mut members = Vec::new();
    let mut visited = 0;
    while let Some(next) = pending.pop() {
        visited += 1;
        if visited > 4096 {
            break;
        }
        members.extend(
            fs::read_to_string(next.join("cgroup.procs"))
                .unwrap_or_default()
                .lines()
                .filter_map(|pid| pid.parse::<u32>().ok())
                .filter(|pid| *pid > 1),
        );
        if let Ok(entries) = fs::read_dir(&next) {
            pending.extend(
                entries
                    .flatten()
                    .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                    .map(|entry| entry.path()),
            );
        }
    }
    members
}

fn recover_programs_with(
    delegated: &Path,
    mut end_group: impl FnMut(&Path) -> std::result::Result<(), GroupCleanupError>,
    remove_children: impl FnOnce(&Path),
    reap: impl FnOnce(),
) -> std::result::Result<(), RecoverProgramsError> {
    let mut failures = Vec::new();
    if let Err(error) = end_group(&delegated.join(BROKER_GROUP)) {
        failures.push(error);
    }
    let applications = delegated.join(APPLICATIONS_GROUP);
    if let Err(error) = end_group(&applications) {
        failures.push(error);
    }
    remove_children(&applications);
    reap();
    if failures.is_empty() {
        Ok(())
    } else {
        Err(RecoverProgramsError { failures })
    }
}

/// Ends the broker's helpers and launches (which cannot outlive their compositor) after a broker
/// exit so the next broker starts with an empty desktop.
/// Leaves the supervisor and the login's PAM leader running.
fn recover_programs(scope: &Path) -> std::result::Result<(), RecoverProgramsError> {
    recover_programs_with(
        &scope.join("seeddesk"),
        |group| end_programs(group, Duration::from_secs(5)),
        remove_child_groups,
        || reap_orphans(None),
    )
}

/// Empties `active` and `snapshots` before a broker starts: keeps each folder's mode, ignores
/// missing/non-dir/symlink roots, unseals sealed dirs, and removes entries without following
/// symlinks.
/// Failures are logged to stderr and never stop the launch.
fn empty_managed_folders(active: &Path, snapshots: &Path) {
    for folder in [active, snapshots] {
        match fs::symlink_metadata(folder) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => {
                eprintln!(
                    "seeddesk: could not inspect program folder {} before the broker start: {error}",
                    folder.display()
                );
                continue;
            }
            Ok(metadata) if !metadata.file_type().is_dir() => {
                eprintln!(
                    "seeddesk: program folder {} is not a real directory; left as it is",
                    folder.display()
                );
                continue;
            }
            Ok(_) => {}
        }
        let entries = match fs::read_dir(folder) {
            Ok(entries) => entries,
            Err(error) => {
                eprintln!(
                    "seeddesk: could not list program folder {} before the broker start: {error}",
                    folder.display()
                );
                continue;
            }
        };
        let mut removed = 0usize;
        for entry in entries {
            let result = entry.map_err(anyhow::Error::from).and_then(|entry| {
                crate::generation::bundle::discard_generation_bundle(&entry.path())
            });
            match result {
                Ok(()) => removed += 1,
                Err(error) => eprintln!(
                    "seeddesk: could not remove an entry of program folder {} before the broker start: {error:#}",
                    folder.display()
                ),
            }
        }
        if removed > 0 {
            eprintln!(
                "seeddesk: removed {removed} earlier entries from {} before the broker start",
                folder.display()
            );
        }
    }
}

/// Enforce the empty-cgroup barrier before spawning a replacement broker:
/// if cleanup could not confirm empty desktop groups, roll back any pending
/// trial and stop supervision rather than starting a colliding broker.
fn enforce_cleanup_barrier<E>(
    cleanup: std::result::Result<(), E>,
    orderly_restart: bool,
    on_trial_rollback: impl FnOnce(bool, &E),
    on_abort: impl FnOnce(&E),
) -> std::result::Result<(), E> {
    match cleanup {
        Ok(()) => Ok(()),
        Err(error) => {
            on_trial_rollback(orderly_restart, &error);
            on_abort(&error);
            Err(error)
        }
    }
}

/// Remove the emptied groups below `group`, deepest first, so the next
/// broker numbers its launches into an empty tree. A group that still holds
/// a program refuses its removal and stays.
fn remove_child_groups(group: &Path) {
    let mut pending = vec![group.to_path_buf()];
    let mut found = Vec::new();
    while let Some(next) = pending.pop() {
        if found.len() > 4096 {
            break;
        }
        if let Ok(entries) = fs::read_dir(&next) {
            for entry in entries.flatten() {
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    pending.push(entry.path());
                    found.push(entry.path());
                }
            }
        }
    }
    for child in found.iter().rev() {
        let _ = fs::remove_dir(child);
    }
}

/// Reaps exited children except `keep` (collected by the broker's own wait).
/// As login subreaper, the supervisor inherits orphaned processes that would otherwise stay zombies
/// for the rest of the login.
fn reap_orphans(keep: Option<u32>) {
    // Only the supervisor's main task spawns children and receives reparented
    // orphans, so its children list holds all of them; the socket responder
    // spawns no processes. Without that kernel list, reap in the order waitid
    // offers.
    // SAFETY: getpid has no preconditions.
    let own = unsafe { libc::getpid() };
    if let Ok(children) = fs::read_to_string(format!("/proc/self/task/{own}/children")) {
        for pid in children
            .split_whitespace()
            .filter_map(|pid| pid.parse::<i32>().ok())
        {
            if keep != Some(pid as u32) {
                // SAFETY: WNOHANG waitpid of one child reads only its status.
                unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) };
            }
        }
        return;
    }
    loop {
        // SAFETY: waitid writes only the siginfo it is given; WNOWAIT leaves
        // the child waitable, so its owner can still collect it.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let peeked = unsafe {
            libc::waitid(
                libc::P_ALL,
                0,
                &raw mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        // SAFETY: waitid filled si_pid, or left the zeroed value.
        let pid = unsafe { info.si_pid() };
        if peeked != 0 || pid <= 0 || keep == Some(pid as u32) {
            return;
        }
        // SAFETY: waitpid on a child just seen ended reads only its status.
        if unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) } != pid {
            return;
        }
    }
}

/// The broker's group in the login's delegated part, which the supervisor
/// makes and starts each broker in.
const BROKER_GROUP: &str = "seeddesk-generation";
const APPLICATIONS_GROUP: &str = "seeddesk-applications";
const SAVED_BUILD_RECORDER_GROUP: &str = "seeddesk-saved-build-recorder";

fn signal(pidfd: &impl std::os::fd::AsFd, signal: i32) -> io::Result<()> {
    use std::os::fd::AsRawFd as _;
    // SAFETY: pidfd_send_signal reads only the descriptor and signal number.
    let result = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            pidfd.as_fd().as_raw_fd(),
            signal,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        )
    };
    if result == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn nonzero_random() -> u64 {
    loop {
        let value = uuid::Uuid::new_v4().as_u64_pair().0;
        if value != 0 {
            return value;
        }
    }
}

struct Restarting {
    nonce: u64,
    deadline: std::time::Instant,
    killed: bool,
    log_filter: Option<String>,
}

/// Only a confirmed orderly restart forwards an ephemeral `log_filter` override
/// to the next broker spawn; crashes, failed restarts, and plain restarts reset
/// cleanly to the default filter.
fn next_spawn_log_filter(orderly_restart: bool, requested: Option<String>) -> Option<String> {
    if orderly_restart {
        requested
    } else {
        None
    }
}

#[derive(Default)]
struct Registered {
    token: u64,
    pid: u32,
    ready: bool,
    restart: Option<(u32, u64)>,
}
impl Registered {
    fn state(&self) -> seeddesk::session_supervisor::BrokerState {
        let (restart_pid, restart_nonce) = self.restart.unwrap_or((0, 0));
        seeddesk::session_supervisor::BrokerState {
            token: self.token,
            pid: self.pid,
            ready: self.ready,
            restart_pid,
            restart_nonce,
        }
    }
}

struct ActiveBroker {
    pidfd: OwnedFd,
    ending: bool,
    restarting: Option<Restarting>,
}

#[derive(Default)]
struct SharedSupervision {
    registered: Registered,
    active: Option<ActiveBroker>,
}

struct SupervisionControl {
    state: Mutex<SharedSupervision>,
    /// Wakes the main loop when the responder starts a Restart to arm the 10 s `SIGKILL` fallback.
    restart_wake: seeddesk_wait::Wake,
}

impl SupervisionControl {
    fn new() -> io::Result<Self> {
        Ok(Self {
            state: Mutex::new(SharedSupervision::default()),
            restart_wake: seeddesk_wait::Wake::new()?,
        })
    }

    fn lock(&self) -> MutexGuard<'_, SharedSupervision> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn broker_state(&self) -> seeddesk::session_supervisor::BrokerState {
        self.lock().registered.state()
    }

    fn register_broker(&self, token: u64, pid: u32, pidfd: OwnedFd) {
        let mut state = self.lock();
        state.registered = Registered {
            token,
            pid,
            ready: false,
            restart: None,
        };
        state.active = Some(ActiveBroker {
            pidfd,
            ending: false,
            restarting: None,
        });
    }

    fn mark_ready(&self) {
        let mut state = self.lock();
        if state.active.is_some() {
            state.registered.ready = true;
        }
    }

    fn mark_ending(&self) {
        if let Some(active) = self.lock().active.as_mut() {
            active.ending = true;
        }
    }

    fn clear_broker(&self) -> Option<(u64, Option<String>)> {
        let mut state = self.lock();
        let restart = state
            .active
            .take()
            .and_then(|active| active.restarting)
            .map(|restart| (restart.nonce, restart.log_filter));
        state.registered = Registered::default();
        let _ = self.restart_wake.clear();
        restart
    }

    fn request_restart(&self, log_filter: Option<String>) -> Result<u64, String> {
        let mut guard = self.lock();
        let state = &mut *guard;
        let Some(active) = state.active.as_mut() else {
            return Err("the broker is not ready to restart".to_owned());
        };
        if !state.registered.ready
            || active.restarting.is_some()
            || active.ending
            || seeddesk_wait::ready(
                &active.pidfd,
                seeddesk_wait::Interest::Readable,
                &seeddesk_wait::Now,
            )
            .unwrap_or(false)
        {
            return Err("the broker is not ready to restart".to_owned());
        }
        let nonce = nonzero_random();
        let token = state.registered.token;
        state.registered.restart = Some((state.registered.pid, nonce));
        active.restarting = Some(Restarting {
            nonce,
            // login bound: a Restart the person asked of a ready
            // broker; its start is judged anew afterwards.
            deadline: WATCH.deadline(Duration::from_secs(10)),
            killed: false,
            log_filter,
        });
        if let Err(error) = signal(&active.pidfd, libc::SIGTERM) {
            state.registered.restart = None;
            active.restarting = None;
            return Err(error.to_string());
        }
        drop(guard);
        let _ = self.restart_wake.wake();
        Ok(token)
    }

    fn check_restart_kill(&self, now: std::time::Instant, pidfd: &impl AsFd) -> io::Result<()> {
        let due = {
            let mut state = self.lock();
            if let Some(restart) = state
                .active
                .as_mut()
                .and_then(|active| active.restarting.as_mut())
            {
                if !restart.killed && now >= restart.deadline {
                    restart.killed = true;
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        if due {
            signal(pidfd, libc::SIGKILL)?;
        }
        Ok(())
    }

    fn restart_next_look(&self, now: std::time::Instant) -> Option<Duration> {
        self.lock()
            .active
            .as_ref()
            .and_then(|active| active.restarting.as_ref())
            .filter(|restart| !restart.killed)
            .map(|restart| restart.deadline.saturating_duration_since(now))
    }
}

fn dispatch_question(
    question: seeddesk::session_supervisor::Question,
    shared: &SupervisionControl,
    login: &seeddesk::session_supervisor::Login,
    prepared_login_contract: u32,
) -> Result<seeddesk::session_supervisor::Answer, String> {
    use seeddesk::session_supervisor::{Answer, Question};
    match question {
        Question::State => Ok(Answer::State(shared.broker_state())),
        Question::Login => Ok(Answer::Login(login.clone())),
        Question::LoginContract => Ok(Answer::LoginContract(prepared_login_contract)),
        Question::Restart => shared
            .request_restart(None)
            .map(|original| Answer::Restarting { original }),
        Question::RestartWithLogFilter(filter) => shared
            .request_restart(Some(filter))
            .map(|original| Answer::Restarting { original }),
    }
}

fn responder_loop(
    listener: seeddesk::session_supervisor::Listener,
    shared: Arc<SupervisionControl>,
    login: seeddesk::session_supervisor::Login,
    prepared_login_contract: u32,
    stop: Arc<seeddesk_wait::Flag>,
) -> seeddesk::session_supervisor::Listener {
    use seeddesk::session_supervisor::answer;
    use seeddesk_wait::descriptor_limit::{AcceptRefusals, Accepted};

    let mut refusals = AcceptRefusals::new();
    while !stop.is_raised() {
        let mut watches = [
            libc::pollfd {
                fd: listener.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: stop.as_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: both descriptors are owned for the duration of this call.
        let polled = unsafe { libc::poll(watches.as_mut_ptr(), watches.len() as _, -1) };
        if polled < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            eprintln!(
                "seeddesk: session supervisor socket poll failed: {}",
                io::Error::last_os_error()
            );
            break;
        }
        if stop.is_raised() {
            break;
        }
        if watches[0].revents & (libc::POLLERR | libc::POLLNVAL) != 0 {
            eprintln!("seeddesk: session supervisor socket closed unexpectedly");
            break;
        }
        if watches[0].revents == 0 {
            continue;
        }
        for _ in 0..64 {
            if stop.is_raised() {
                break;
            }
            match refusals.accept(|| listener.next(), Some(stop.as_fd())) {
                Accepted::Connection {
                    value: Some((stream, question)),
                    recovered,
                } => {
                    if recovered {
                        eprintln!("seeddesk: session supervisor socket accepts connections again");
                    }
                    let reply =
                        dispatch_question(question, &shared, &login, prepared_login_contract);
                    answer(stream, reply);
                }
                Accepted::Connection { value: None, .. } => break,
                Accepted::Paused { first } => {
                    if first {
                        eprintln!(
                            "seeddesk: session supervisor socket has no free descriptors; pausing accepts"
                        );
                    }
                    break;
                }
                Accepted::Failed(error) => {
                    eprintln!("seeddesk: session supervisor socket accept failed: {error}");
                    break;
                }
            }
        }
    }
    listener
}

/// Owns the `session-supervisor-v1` listener on a dedicated responder thread
/// so status, login, contract, and Restart queries stay responsive throughout
/// startup preparation, cleanup, crash-report collection, pacing, and launch.
struct SupervisorServer {
    shared: Arc<SupervisionControl>,
    login: seeddesk::session_supervisor::Login,
    prepared_login_contract: u32,
    stop: Arc<seeddesk_wait::Flag>,
    responder: Option<JoinHandle<seeddesk::session_supervisor::Listener>>,
    /// Keeps the bound listener intact (un-dropped) during `fexecve` handoff.
    paused: Option<seeddesk::session_supervisor::Listener>,
}

impl SupervisorServer {
    fn start(
        listener: seeddesk::session_supervisor::Listener,
        login: seeddesk::session_supervisor::Login,
        prepared_login_contract: u32,
    ) -> io::Result<Self> {
        let shared = Arc::new(SupervisionControl::new()?);
        let stop = Arc::new(seeddesk_wait::Flag::new()?);
        let responder = Self::spawn_responder(
            listener,
            Arc::clone(&shared),
            login.clone(),
            prepared_login_contract,
            Arc::clone(&stop),
        )?;
        Ok(Self {
            shared,
            login,
            prepared_login_contract,
            stop,
            responder: Some(responder),
            paused: None,
        })
    }

    fn spawn_responder(
        listener: seeddesk::session_supervisor::Listener,
        shared: Arc<SupervisionControl>,
        login: seeddesk::session_supervisor::Login,
        prepared_login_contract: u32,
        stop: Arc<seeddesk_wait::Flag>,
    ) -> io::Result<JoinHandle<seeddesk::session_supervisor::Listener>> {
        std::thread::Builder::new()
            .name("session-supervisor-socket".to_owned())
            .spawn(move || responder_loop(listener, shared, login, prepared_login_contract, stop))
    }

    fn restart_wake(&self) -> &seeddesk_wait::Wake {
        &self.shared.restart_wake
    }

    fn register_broker(&self, token: u64, pid: u32, pidfd: OwnedFd) {
        self.shared.register_broker(token, pid, pidfd);
    }

    fn mark_ready(&self) {
        self.shared.mark_ready();
    }

    fn mark_ending(&self) {
        self.shared.mark_ending();
    }

    fn clear_broker(&self) -> Option<(u64, Option<String>)> {
        self.shared.clear_broker()
    }

    fn check_restart_kill(&self, now: std::time::Instant, pidfd: &impl AsFd) -> io::Result<()> {
        self.shared.check_restart_kill(now, pidfd)
    }

    fn restart_next_look(&self, now: std::time::Instant) -> Option<Duration> {
        self.shared.restart_next_look(now)
    }

    /// Stop and join the responder thread right before `fexecve`, retaining the
    /// bound listener without dropping it so the socket path stays in place for
    /// the successor (and can resume cleanly if `fexecve` fails).
    fn pause_for_handoff(&mut self) {
        self.stop.raise();
        if let Some(handle) = self.responder.take() {
            match handle.join() {
                Ok(listener) => self.paused = Some(listener),
                Err(_) => eprintln!("seeddesk: session supervisor socket responder panicked"),
            }
        }
    }

    fn resume_after_handoff(&mut self) {
        let Some(listener) = self.paused.take() else {
            return;
        };
        let stop = match seeddesk_wait::Flag::new() {
            Ok(stop) => Arc::new(stop),
            Err(error) => {
                eprintln!(
                    "seeddesk: could not allocate stop flag to resume session supervisor socket: {error}"
                );
                self.paused = Some(listener);
                return;
            }
        };
        match Self::spawn_responder(
            listener,
            Arc::clone(&self.shared),
            self.login.clone(),
            self.prepared_login_contract,
            Arc::clone(&stop),
        ) {
            Ok(handle) => {
                self.stop = stop;
                self.responder = Some(handle);
            }
            Err(error) => {
                eprintln!(
                    "seeddesk: could not resume session supervisor socket responder: {error}"
                );
            }
        }
    }
}

impl Drop for SupervisorServer {
    fn drop(&mut self) {
        self.stop.raise();
        if let Some(handle) = self.responder.take() {
            let _ = handle.join();
        }
        drop(self.paused.take());
    }
}

fn ready_build_recorder_command(
    layout: &RuntimeLocations,
    identity: &super::identity::SessionIdentity,
    captured_nonce: Option<&str>,
    captured_root_state: &seeddesk::saved_builds::CurrentRootState,
) -> Option<Command> {
    let Some(nonce) = captured_nonce else {
        eprintln!(
            "seeddesk: skipping saved-build recording because active artifact nonce was unavailable at broker spawn"
        );
        return None;
    };
    let root_state_arg = match captured_root_state {
        seeddesk::saved_builds::CurrentRootState::Valid(id) => id.as_str(),
        seeddesk::saved_builds::CurrentRootState::Absent => "",
        seeddesk::saved_builds::CurrentRootState::Pending => {
            eprintln!(
                "seeddesk: skipping saved-build recording because host root state was pending at broker spawn"
            );
            return None;
        }
        seeddesk::saved_builds::CurrentRootState::Unverified(reason) => {
            eprintln!(
                "seeddesk: skipping saved-build recording because host root state was unverified at broker spawn: {reason}"
            );
            return None;
        }
    };
    let mut command = Command::new(layout.resolve(locations::TRUSTED_CONTROLLER_PATH));
    command
        .arg("record-ready-build")
        .arg("--expected-artifact-nonce")
        .arg(nonce)
        .arg("--root-state-id")
        .arg(root_state_arg)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &identity.home)
        .env("XDG_RUNTIME_DIR", layout.xdg_runtime_directory())
        .env("LANG", "C.UTF-8")
        .current_dir("/")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::inherit());
    Some(command)
}

fn spawn_ready_build_recorder(
    layout: &RuntimeLocations,
    identity: &super::identity::SessionIdentity,
    scope: &Path,
    captured_nonce: Option<&str>,
    captured_root_state: &seeddesk::saved_builds::CurrentRootState,
) {
    use std::os::unix::{fs::OpenOptionsExt, process::CommandExt};
    let Some(mut command) =
        ready_build_recorder_command(layout, identity, captured_nonce, captured_root_state)
    else {
        return;
    };
    let group = scope.join("seeddesk").join(SAVED_BUILD_RECORDER_GROUP);
    match fs::create_dir(&group) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => {
            eprintln!("seeddesk: could not create saved-build recorder cgroup: {error}");
            return;
        }
    }
    let cgroup_procs = match fs::OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(group.join("cgroup.procs"))
    {
        Ok(file) => file,
        Err(error) => {
            eprintln!("seeddesk: could not open saved-build recorder cgroup.procs: {error}");
            return;
        }
    };
    // SAFETY: The closure runs in the forked child before exec and uses only
    // async-signal-safe syscalls (`getpid`, `write`, `setpriority`) with stack
    // storage and zero heap allocations. `cgroup_procs` carries `O_CLOEXEC`.
    unsafe {
        command.pre_exec(move || {
            let mut pid = libc::getpid();
            if pid <= 0 {
                return Err(io::Error::from_raw_os_error(libc::EINVAL));
            }
            let mut digits = [0u8; 24];
            let mut pos = digits.len();
            pos -= 1;
            digits[pos] = b'\n';
            while pid > 0 {
                pos -= 1;
                digits[pos] = b'0' + (pid % 10) as u8;
                pid /= 10;
            }
            let slice = &digits[pos..];
            let mut written = 0usize;
            while written < slice.len() {
                let result = libc::write(
                    cgroup_procs.as_raw_fd(),
                    slice[written..].as_ptr().cast(),
                    slice.len() - written,
                );
                if result < 0 {
                    let error = io::Error::last_os_error();
                    if error.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(error);
                }
                if result == 0 {
                    return Err(io::Error::from_raw_os_error(libc::EIO));
                }
                written += result as usize;
            }
            let _ = libc::setpriority(libc::PRIO_PROCESS, 0, 19);
            Ok(())
        });
    }
    if let Err(error) = command.spawn() {
        eprintln!("seeddesk: could not start saved-build recorder: {error}");
    }
}

/// Login session supervisor started once by root: launches the broker as the account, authenticates
/// readiness/watchdog, handles Restart, recovers locked after failure, and exits with the login.
pub(crate) fn supervise() -> Result<()> {
    use seeddesk::session_supervisor as supervisor;
    let console = match std::env::var(supervisor::SUPERVISOR_ENV).as_deref() {
        Ok(supervisor::CONSOLE) => true,
        Ok(supervisor::DISPLAY_MANAGER) => false,
        _ => anyhow::bail!("this login's supervisor was started without its route"),
    };
    let handoff = handed_over(std::env::var_os(HANDOFF_ENV).as_deref())?;
    let login = LoginSession::from_lookup(|name| {
        if name == login_session::LOGIN_SESSION_LEADER_START_ENV {
            let leader = std::env::var(login_session::LOGIN_SESSION_LEADER_ENV)
                .ok()?
                .parse()
                .ok()?;
            return login_session::process_start_ticks(leader).map(|ticks| ticks.to_string());
        }
        std::env::var(name).ok()
    })?;
    let identity = super::identity::account_identity(unsafe { libc::geteuid() })?;
    let layout = RuntimeLocations::from_session()?;
    ensure!(
        layout.uid() == identity.uid,
        "account launch requires its explicit committed layout"
    );
    let prepared =
        spawner::prepared_login_contract(std::env::var_os(spawner::LOGIN_CONTRACT_ENV).as_deref())?;
    // Before the session descriptors are taken: a build that cannot carry
    // this login starts one that can in this same process, descriptors and
    // all.
    if !spawner::SPOKEN_LOGIN_CONTRACTS.contains(&prepared) {
        let project =
            std::env::var_os("SEEDDESK_PROJECT_ROOT").context("root names no project root")?;
        let Err(error) = start_a_build_speaking(&layout, Path::new(&project), &[prepared], true);
        return Err(error);
    }
    let descriptors = supervisor::session_descriptors()?;
    // SAFETY: root started this supervisor holding the guard's pidfd here.
    let guard = unsafe {
        <std::os::fd::OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(
            spawner::Slot::SESSION_GUARD.number(),
        )
    };
    // SAFETY: F_SETFD on the descriptor just taken reads no memory.
    unsafe { libc::fcntl(guard.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
    let scope = prepare_login_activation(
        console && handoff.is_none(),
        || {
            login.verify_logind(identity.uid)?;
            let recorded = supervisor::recorded_login_scope()?;
            ensure!(
                login.placement().is_some_and(|p| p.scope == recorded),
                "root prepared another login"
            );
            // Root alone places a process in the login's supervisor group;
            // a second copy started inside the login is refused here,
            // before it could take the socket or start a broker.
            ensure!(
                supervisor::placed_in_supervisor_group(&recorded)?,
                "this login already has its session supervisor"
            );
            Ok(recorded)
        },
        // An ordinary launch may start from the parallel desktop. Activate
        // only our proved console login before the broker needs DRM access;
        // display-manager activation remains with the display manager.
        || login.activate(identity.uid),
    )?;
    // What an ended broker leaves comes to this supervisor, which reaps it,
    // rather than to the root opener that waits only for its own children.
    // SAFETY: PR_SET_CHILD_SUBREAPER reads no memory.
    if unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) } != 0 {
        return Err(io::Error::last_os_error()).context("adopt what an ended broker leaves");
    }
    seeddesk::runtime_installation::prepare_session_socket_directory(&layout)?;
    let listener = supervisor::Listener::bind(layout.runtime_directory())?;
    let answers = supervisor::Login {
        uid: identity.uid,
        id: login.id.clone(),
        leader: login.leader,
        vt: login.vt,
        greeter_seat: login.greeter_seat.clone(),
    };
    let mut server = SupervisorServer::start(listener, answers, prepared)
        .context("start session supervisor socket responder")?;
    let generation = scope.join("seeddesk").join(BROKER_GROUP);
    match fs::create_dir(&generation) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error).context("make the broker's group"),
    }
    let project =
        std::env::var_os("SEEDDESK_PROJECT_ROOT").context("root names no project root")?;
    if handoff.is_none() {
        record_checkout(&layout, Path::new(&project));
    }
    let mut refresh = if handoff.is_some() {
        super::account_refresh::Refresh::idle()
    } else {
        super::account_refresh::Refresh::prepare(&layout, Path::new(&project))
    };
    let session_slots = [
        (
            descriptors.temporary.as_fd(),
            spawner::Slot::PRIVATE_TEMPORARY,
        ),
        (
            descriptors.machine_temporary.as_fd(),
            spawner::Slot::MACHINE_TEMPORARY,
        ),
        (descriptors.machine_x11.as_fd(), spawner::Slot::MACHINE_X11),
    ];
    let mut locked = handoff.unwrap_or(false);
    let mut next_log_filter: Option<String> = None;
    let holder_started = WATCH.now();
    let mut recovery = RecoveryPolicy::default();
    let mut first = true;
    loop {
        // Never before this supervisor's own first broker, while the login's
        // build trial still holds its predecessor in memory, or while an
        // ephemeral log_filter override is queued for this restart.
        if !std::mem::take(&mut first) && !refresh.is_pending() && next_log_filter.is_none() {
            hand_over_to_installed(&layout, &identity, locked, prepared, &mut server);
        }
        let spawn_log_filter = next_log_filter.take();
        let notification = Notification::open(layout.runtime_directory())?;
        let invocation = uuid::Uuid::new_v4().simple().to_string();
        let mut command = match empty_program_folders_and_build_broker_command(
            &layout,
            &identity,
            &login,
            &notification.path,
            locked,
            &invocation,
            Path::new(&project),
            spawn_log_filter.as_deref(),
        ) {
            Ok(command) => command,
            Err(error) if refresh.is_pending() => {
                refresh.failed(&layout, &format!("{error:#}"))?;
                locked = true;
                continue;
            }
            Err(error) => {
                if restart_trial_restored(&layout, 0) {
                    locked = true;
                    continue;
                }
                return Err(error);
            }
        };
        command.env(supervisor::DESCRIPTORS_ENV, supervisor::DESCRIPTORS_VALUE);
        let run = command
            .get_envs()
            .find(|(key, _)| *key == "SEEDDESK_RUN_ID")
            .and_then(|(_, value)| value)
            .and_then(|value| value.to_str())
            .context("account broker command omitted its run identity")?
            .to_owned();
        let streams = spawner::Streams {
            input: spawner::Stream::Null,
            output: spawner::Stream::Inherit,
            error: spawner::Stream::Inherit,
        };
        // Recovery can take time. Recheck at the actual launch boundary, even
        // when the previous exit still belonged to a live login.
        if !recovery_permitted(&login, identity.uid) {
            return Ok(());
        }
        let mut evidence_launch = super::account_reports::LaunchEvidence::capture(WATCH.wall());
        let captured_nonce = match seeddesk::saved_builds::read_active_artifact_nonce(&layout) {
            Ok(nonce) => nonce,
            Err(error) => {
                eprintln!(
                    "seeddesk: could not read active artifact nonce at broker spawn: {error:#}"
                );
                None
            }
        };
        let captured_root_state = seeddesk::saved_builds::read_current_root_state();
        if let seeddesk::saved_builds::CurrentRootState::Unverified(ref reason) =
            captured_root_state
        {
            eprintln!("seeddesk: current-root-state-id is unverified at broker spawn: {reason}");
        }
        let mut launch = spawner::ChildCommand::from_command(&command);
        for (descriptor, slot) in session_slots {
            launch.inherit(descriptor, slot);
        }
        let mut child =
            match spawner::spawn_broker(&launch, &generation.join("cgroup.procs"), streams) {
                Ok(child) => child,
                Err(error) if refresh.is_pending() => {
                    refresh.failed(&layout, &error.to_string())?;
                    locked = true;
                    continue;
                }
                Err(error) => {
                    if restart_trial_restored(&layout, 0) {
                        locked = true;
                        continue;
                    }
                    return Err(error).context("start the account broker");
                }
            };
        let token = nonzero_random();
        let pidfd = child.pidfd()?;
        server.register_broker(token, child.id(), pidfd.try_clone()?);
        evidence_launch.observe_broker(child.id(), &pidfd);
        // The broker's group is its own and its desktop generation's: what
        // they wait for the machine is busy time, not the broker's, and so is
        // what the whole machine waits (`free_time`).
        let mut busy = free_time::Reader::of_group(&generation);
        let held = || seeddesk::clock::held::holds(WATCH.name());
        let (judged_on, first) = busy.read();
        let mut clock = FreeTime::start(WATCH.now(), judged(held(), first));
        let mut supervision = Supervision::new(WATCHDOG_TIMEOUT);
        // Announced in the journal while root's test clock holds this
        // supervision, and what wakes it when a test moves that clock.
        let mut held_wait = seeddesk::clock::held::HeldWait::start(WATCH.name());
        let moves = seeddesk::clock::held::moves();
        let mut previous_look = None;
        let mut failed = false;
        let mut stopped = None;
        let mut logout = false;
        let mut guard_ended = false;
        eprintln!(
            "seeddesk: account_broker_started pid={} login={} locked={locked} judged_on={judged_on:?}",
            child.id(),
            login.id
        );
        loop {
            reap_orphans(Some(child.id()));
            let now = WATCH.now();
            let stood = held() && previous_look.replace(now) == Some(now);
            // A hold switched on mid-wait is announced from this look on.
            held_wait.look();
            let elapsed = clock.observe(now, judged(held(), busy.read().1));
            if !supervision.is_ending() && !failed && supervision.expired(elapsed) {
                eprintln!(
                    "seeddesk: account broker {} {} timed out after {} ms of free time ({} ms on the clock); restarting locked",
                    child.id(),
                    if supervision.ready {
                        "watchdog"
                    } else {
                        "readiness"
                    },
                    elapsed.free.as_millis(),
                    elapsed.wall.as_millis()
                );
                server.mark_ending();
                signal(&pidfd, libc::SIGABRT)?;
                supervision.ending(elapsed, ABORT_GRACE);
                failed = true;
            }
            if supervision.kill_due(elapsed) {
                signal(&pidfd, libc::SIGKILL)?;
            }
            server.check_restart_kill(now, &pidfd)?;
            let mut watches = [
                libc::pollfd {
                    fd: pidfd.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: notification.socket.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: server.restart_wake().as_fd().as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: if guard_ended { -1 } else { guard.as_raw_fd() },
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: moves.as_ref().map_or(-1, |moves| moves.as_fd().as_raw_fd()),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            let next = [
                supervision.next_look(elapsed, !supervision.is_ending() && !failed),
                server.restart_next_look(now),
            ]
            .into_iter()
            .flatten()
            .min();
            let next = standing_look(next, stood);
            let timeout = next.map_or(-1, |next| {
                next.as_millis().saturating_add(1).min(i32::MAX as u128) as i32
            });
            // login bound: wakes at the supervision's next look, which its
            // free-time clock computes; the poll itself ends nothing.
            let result = unsafe { libc::poll(watches.as_mut_ptr(), watches.len() as _, timeout) };
            if result < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(io::Error::last_os_error().into());
            }
            if watches[4].revents != 0 {
                // A test moved the test clock: the next look reads it.
                if let Some(moves) = &moves {
                    moves.clear()?;
                }
            }
            if watches[2].revents != 0 {
                // The socket responder started a Restart: the next look arms
                // its 10-second SIGKILL fallback.
                server.restart_wake().clear()?;
            }
            if watches[3].revents != 0 {
                // Every guarded connect fails while the guard is gone: the
                // login ends, with that reason.
                eprintln!("seeddesk: the session's X11 guard ended; the login ends");
                guard_ended = true;
                logout = true;
                server.mark_ending();
                signal(&pidfd, libc::SIGTERM)?;
                supervision.ending(clock.elapsed(), GUARD_END_GRACE);
            }
            // A bounded drain cannot starve pidfd or watchdog observations.
            for _ in 0..64 {
                let Some(pulses) = notification.receive(child.id(), identity.uid)? else {
                    break;
                };
                for pulse in pulses {
                    if pulse == Pulse::Logout {
                        logout = true;
                    }
                    if let Pulse::Stopped { nonce, locked } = pulse {
                        stopped = Some((nonce, locked));
                    }
                    if !failed
                        && supervision.receive(
                            clock.observe(WATCH.now(), judged(held(), busy.read().1)),
                            pulse,
                        )
                        && pulse == Pulse::Ready
                    {
                        recovery.reached_readiness();
                        if let Err(error) = refresh.ready(&layout) {
                            eprintln!("seeddesk: refreshed broker readiness failed: {error:#}");
                            server.mark_ending();
                            signal(&pidfd, libc::SIGABRT)?;
                            supervision.ending(clock.elapsed(), ABORT_GRACE);
                            failed = true;
                            break;
                        }
                        server.mark_ready();
                        eprintln!(
                            "seeddesk: account_broker_ready pid={} login={}",
                            child.id(),
                            login.id
                        );
                        if console {
                            ensure!(
                                unsafe { libc::write(0, b"R".as_ptr().cast(), 1) } == 1,
                                "tell the fixed opener the broker is ready: {}",
                                io::Error::last_os_error()
                            );
                        }
                        spawn_ready_build_recorder(
                            &layout,
                            &identity,
                            &scope,
                            captured_nonce.as_deref(),
                            &captured_root_state,
                        );
                    }
                }
            }
            if watches[0].revents != 0 {
                break;
            }
        }
        let status = child.wait()?;
        let (nonce, requested_log_filter) = match server.clear_broker() {
            Some((nonce, log_filter)) => (Some(nonce), log_filter),
            None => (None, None),
        };
        drop(held_wait);
        if let Err(error) = seeddesk::session_provenance::finish_account(
            &layout,
            &invocation,
            child.id(),
            std::os::fd::AsFd::as_fd(&pidfd),
        ) {
            eprintln!("seeddesk: account session provenance exit hook failed: {error:#}");
        }
        if guard_ended {
            end_login_programs(&scope);
            return Ok(());
        }
        let duty = exit_duty(status.success(), failed, nonce, stopped, logout);
        let orderly_restart = orderly_restart(status.success(), failed, nonce, stopped);
        if duty != ExitDuty::Logout && !recovery_permitted(&login, identity.uid) {
            end_login_programs(&scope);
            return Ok(());
        }
        if duty == ExitDuty::Logout {
            end_login_programs(&scope);
            return Ok(());
        }
        // The next broker starts with an empty desktop: nothing of this one,
        // and none of its launches, outlives it.
        let cleanup = recover_programs(&scope);
        if exit_report_required(&duty, orderly_restart) {
            if let Err(error) = super::account_reports::collect(
                &layout,
                child.id(),
                &invocation,
                &scope,
                &run,
                status,
                failed,
                &evidence_launch,
            ) {
                eprintln!("seeddesk: account crash evidence could not finish: {error:#}");
            }
        }
        enforce_cleanup_barrier(
            cleanup,
            orderly_restart,
            |orderly, error| {
                if let Err(rollback) = refresh.failed(
                    &layout,
                    &format!("broker exited with {status} and desktop cleanup failed: {error}"),
                ) {
                    eprintln!(
                        "seeddesk: login runtime rollback after failed cleanup failed: {rollback:#}"
                    );
                }
                if !orderly {
                    let _ = restart_trial_restored(&layout, restart_trial_exit_token(token));
                }
            },
            |error| {
                cleanup_stopped(&layout, error);
                return_dedicated_cores();
            },
        )
        .context("previous desktop programs could not be confirmed ended; refusing to start a replacement broker")?;
        if refresh.failed(&layout, &format!("broker exited with {status}"))? {
            locked = true;
            continue;
        }
        if !orderly_restart && restart_trial_restored(&layout, restart_trial_exit_token(token)) {
            locked = true;
            continue;
        }
        let ExitDuty::Recover { locked: next } = duty else {
            unreachable!()
        };
        if !orderly_restart {
            let Some(delay) = recovery.failure(
                WATCH.now().saturating_duration_since(holder_started),
                supervision.ready,
            ) else {
                recovery_stopped(&layout, status);
                end_login_programs(&scope);
                return Ok(());
            };
            // Pace abnormal exits; nonce-confirmed restarts incur no delay.
            #[allow(clippy::disallowed_methods)]
            // sleep: exempt paces the restart of a broker that already ended; it waits on no peer
            let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(delay));
        }
        eprintln!("seeddesk: account broker exited with {status}; replacing it locked={next}");
        next_log_filter = next_spawn_log_filter(orderly_restart, requested_log_filter);
        locked = next;
    }
}

fn return_dedicated_cores() {
    for (group, result) in seeddesk::dedicated_cores::end_every_group(
        &mut seeddesk::dedicated_cores::SystemHierarchy::new(),
    ) {
        if let Err(error) = result {
            eprintln!("seeddesk: dedicated cores of {group} could not be returned: {error}");
        }
    }
}

/// The supervisor's part of ending the login: return any dedicated cores and
/// end every program of the desktop. Root (console) or the display manager's
/// session program then ends the rest of the login.
fn end_login_programs(scope: &Path) {
    return_dedicated_cores();
    if let Err(error) = recover_programs(scope) {
        eprintln!(
            "seeddesk: could not confirm all desktop programs ended before login exit: {error}"
        );
    }
    let recorder = scope.join("seeddesk").join(SAVED_BUILD_RECORDER_GROUP);
    if let Err(error) = end_programs(&recorder, Duration::from_secs(5)) {
        eprintln!(
            "seeddesk: could not confirm saved-build recorder ended before login exit: {error}"
        );
    }
    let _ = fs::remove_dir(&recorder);
}

/// Marks a predecessor handoff in the same login and whether the next broker starts locked.
/// When present, the new supervisor skips first-supervisor work (the login's build trial and
/// putting the login on screen).
const HANDOFF_ENV: &str = "SEEDDESK_SUPERVISOR_HANDOFF";
const HANDOFF_VERSION: &str = "v1";
/// What an installed controller answers, one version a line, when asked which
/// handoffs its session program takes over from. An older build knows no such
/// question and is never handed a login.
pub(crate) const HANDOFF_ARGUMENT: &str = "--seeddesk-session-handoff";
pub(crate) const HANDOFF_VERSIONS: &str = HANDOFF_VERSION;

fn handoff_value(locked: bool) -> String {
    format!(
        "{HANDOFF_VERSION}:{}",
        if locked { "locked" } else { "unlocked" }
    )
}

/// Whether this supervisor took over its login, and whether its first broker
/// starts locked; nothing for a login's first supervisor.
fn handed_over(value: Option<&std::ffi::OsStr>) -> Result<Option<bool>> {
    let Some(value) = value else {
        return Ok(None);
    };
    match value.to_str() {
        Some("v1:locked") => Ok(Some(true)),
        Some("v1:unlocked") => Ok(Some(false)),
        _ => anyhow::bail!("this supervisor was handed its login in an unknown way"),
    }
}

fn takes_over(answer: &str) -> bool {
    answer.lines().any(|line| line.trim() == HANDOFF_VERSION)
}

/// What an installed controller answers, one version a line, when asked
/// which login contract versions its build speaks.
pub(crate) const LOGIN_CONTRACTS_ARGUMENT: &str = "--seeddesk-login-contracts";

fn handoff_and_contract(handoff: &str, contracts: &str, prepared: u32) -> bool {
    takes_over(handoff)
        && contracts
            .lines()
            .any(|line| line.trim().parse::<u32>().ok() == Some(prepared))
}

/// Marks a session program started because the build before it could not
/// carry its login, so a kept build that cannot either is never started again.
const CONTRACT_FALLBACK_ENV: &str = "SEEDDESK_LOGIN_CONTRACT_FALLBACK";
/// The checkout root named to the login's supervisor, kept by the account so
/// a display manager's next login can find the checkout's kept build before
/// root has answered.
const LOGIN_CHECKOUT_NAME: &str = "login-checkout";

fn record_checkout(layout: &RuntimeLocations, project: &Path) {
    use std::os::unix::ffi::OsStrExt;
    let mut bytes = project.as_os_str().as_bytes().to_vec();
    bytes.push(b'\n');
    if let Err(error) = seeddesk::runtime_installation::write_private_file(
        layout
            .resolve(locations::STATE_DIRECTORY)
            .join(LOGIN_CHECKOUT_NAME),
        bytes,
    ) {
        eprintln!("seeddesk: the login's checkout could not be recorded: {error:#}");
    }
}

fn recorded_checkout(layout: &RuntimeLocations) -> Result<PathBuf> {
    let path = layout
        .resolve(locations::STATE_DIRECTORY)
        .join(LOGIN_CHECKOUT_NAME);
    let text = fs::read_to_string(&path).context(
        "no SeedDesk login has recorded your checkout yet, so no kept build can be found",
    )?;
    checkout_text(&text)
}
fn checkout_text(text: &str) -> Result<PathBuf> {
    let checkout = text
        .strip_suffix('\n')
        .filter(|checkout| checkout.starts_with('/') && !checkout.contains(['\n', '\0']))
        .context("the recorded checkout is damaged")?;
    Ok(PathBuf::from(checkout))
}

/// A login this build cannot carry: install the checkout's kept build when it
/// speaks one of the login contract versions `needed`, then run its session
/// program in this same process. Only an error comes back.
fn start_a_build_speaking(
    layout: &RuntimeLocations,
    project: &Path,
    needed: &[u32],
    session_descriptors: bool,
) -> Result<std::convert::Infallible> {
    let spoken = seeddesk::spawner::SPOKEN_LOGIN_CONTRACTS;
    let reason = format!(
        "the installed SeedDesk host part prepares logins this build cannot start (it serves login version {needed:?}; this build speaks {spoken:?})"
    );
    ensure!(
        std::env::var_os(CONTRACT_FALLBACK_ENV).is_none(),
        "{reason}, and the kept build started instead cannot start them either. Run make run-fast from your SeedDesk checkout"
    );
    eprintln!("seeddesk: {reason}; starting your checkout's kept build instead");
    super::account_refresh::install_kept_build_speaking(layout, project, needed)
        .with_context(|| format!("{reason}. Run make run-fast from your SeedDesk checkout"))?;
    run_installed_session_program(layout, session_descriptors, (CONTRACT_FALLBACK_ENV, "1"))
}

/// A copy of this process's standard error as the display manager handed it.
fn original_error_stream() -> Option<fs::File> {
    // SAFETY: F_DUPFD_CLOEXEC on standard error returns a new descriptor.
    let fd = unsafe { libc::fcntl(2, libc::F_DUPFD_CLOEXEC, 3) };
    // SAFETY: fcntl just returned this descriptor, owned only here.
    (fd >= 0).then(|| unsafe { <fs::File as std::os::fd::FromRawFd>::from_raw_fd(fd) })
}

/// Say why this display-manager login could not start where the person can
/// find it: in the display manager's session log, and as a notice the next
/// SeedDesk login shows.
fn report_failed_login(display_manager: Option<fs::File>, error: &anyhow::Error) {
    use std::io::Write;
    let reason = format!("SeedDesk could not start when you last logged in: {error:#}.");
    if let Some(mut stream) = display_manager {
        let _ = writeln!(stream, "{reason}");
    }
    let notice = serde_json::json!({
        "schema": 1,
        "id": uuid::Uuid::new_v4().simple().to_string(),
        "title": "SeedDesk could not start at your last login",
        "reason": reason,
    });
    let written = RuntimeLocations::for_uid(unsafe { libc::geteuid() }).and_then(|layout| {
        seeddesk::runtime_installation::write_private_file(
            layout
                .resolve(locations::STATE_DIRECTORY)
                .join(locations::ACCOUNT_RECOVERY_NOTICE_NAME),
            serde_json::to_vec(&notice)?,
        )
    });
    if let Err(error) = written {
        eprintln!("seeddesk: the failed login could not leave its notice: {error:#}");
    }
}

/// Whether the installed session program is another file than the one this
/// supervisor runs: an account installation replaced it since it started.
fn installed_program_changed(installed: &Path) -> Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let installed = fs::symlink_metadata(installed)?;
    let running = fs::metadata("/proc/self/exe")?;
    Ok((installed.dev(), installed.ino()) != (running.dev(), running.ino()))
}

/// Execs the installed session program in-place with `marker` env, preserving PID (watched by
/// root's opener and the DM), cgroup placement, subreaper role, and fixed-slot
/// `session_descriptors`.
/// Returns only on error, with nothing changed.
fn run_installed_session_program(
    layout: &RuntimeLocations,
    session_descriptors: bool,
    marker: (&str, &str),
) -> Result<std::convert::Infallible> {
    use std::os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    };
    let installed = layout.resolve(locations::SESSION_PROGRAM_PATH);
    let program = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&installed)
        .context("open the installed session program")?;
    let metadata = program.metadata()?;
    ensure!(
        metadata.is_file() && metadata.uid() == unsafe { libc::geteuid() },
        "the installed session program is not the account's own executable"
    );
    let text = |bytes: &[u8]| std::ffi::CString::new(bytes).context("an argument holds NUL");
    let arguments = [text(installed.as_os_str().as_bytes())?];
    let (name, value) = marker;
    let mut environment = Vec::new();
    for (key, value) in std::env::vars_os() {
        if key != name {
            let mut entry = key.as_bytes().to_vec();
            entry.push(b'=');
            entry.extend(value.as_bytes());
            environment.push(text(&entry)?);
        }
    }
    environment.push(text(format!("{name}={value}").as_bytes())?);
    let pointers = |values: &[std::ffi::CString]| {
        values
            .iter()
            .map(|value| value.as_ptr())
            .chain([std::ptr::null()])
            .collect::<Vec<_>>()
    };
    let (argv, envp) = (pointers(&arguments), pointers(&environment));
    // Already at their slots: this process was born with them there.
    let kept = [
        spawner::Slot::PRIVATE_TEMPORARY,
        spawner::Slot::MACHINE_TEMPORARY,
        spawner::Slot::MACHINE_X11,
        spawner::Slot::SESSION_GUARD,
    ]
    .map(spawner::Slot::number);
    let mark = |flags: i32| {
        for fd in kept.into_iter().filter(|_| session_descriptors) {
            // SAFETY: F_SETFD on this process's own fixed descriptor numbers.
            unsafe { libc::fcntl(fd, libc::F_SETFD, flags) };
        }
    };
    mark(0);
    // SAFETY: both vectors end in NULL and outlive the call; on success the
    // process image is replaced and nothing here runs again.
    unsafe { libc::fexecve(program.as_raw_fd(), argv.as_ptr(), envp.as_ptr()) };
    let error = io::Error::last_os_error();
    mark(libc::FD_CLOEXEC);
    Err(error).context("start the installed session program in this login")
}

/// Hand the login to the installed session program, between two brokers, so
/// an installed account build runs its own supervisor without the login
/// ending.
fn hand_over(layout: &RuntimeLocations, locked: bool) -> Result<std::convert::Infallible> {
    run_installed_session_program(layout, true, (HANDOFF_ENV, &handoff_value(locked)))
}

/// Between brokers, hand the login to an installed session program that is
/// new, can take it over and speaks the login contract this login was
/// prepared with; otherwise keep supervising with this one.
fn hand_over_to_installed(
    layout: &RuntimeLocations,
    identity: &super::identity::SessionIdentity,
    locked: bool,
    prepared: u32,
    server: &mut SupervisorServer,
) {
    let installed = layout.resolve(locations::SESSION_PROGRAM_PATH);
    match installed_program_changed(&installed) {
        Ok(true) => {}
        Ok(false) => return,
        Err(error) => {
            eprintln!("seeddesk: the installed session program could not be compared: {error:#}");
            return;
        }
    }
    let probe = crate::artifacts::probe::ArtifactProbeSandbox::new(
        identity.clone(),
        [identity.home.clone()],
    )
    .with_visible_artifacts(layout.resolve(locations::ARTIFACT_DIRECTORY));
    let controller = layout.resolve(locations::TRUSTED_CONTROLLER_PATH);
    let ask = |argument, label| {
        crate::artifacts::probe::ArtifactProbe::output(&probe, &controller, argument, label, 256)
    };
    let answer = ask(HANDOFF_ARGUMENT, "installed session handoff").and_then(|handoff| {
        let contracts = ask(LOGIN_CONTRACTS_ARGUMENT, "installed login contracts")?;
        Ok(handoff_and_contract(&handoff, &contracts, prepared))
    });
    match answer {
        Ok(true) => {
            eprintln!("seeddesk: account_supervisor_handoff locked={locked}");
            server.pause_for_handoff();
            let Err(error) = hand_over(layout, locked);
            server.resume_after_handoff();
            eprintln!("seeddesk: this supervisor keeps the login: {error:#}");
        }
        Ok(false) => eprintln!(
            "seeddesk: the installed session program cannot take over this login; this supervisor keeps it"
        ),
        Err(error) => eprintln!(
            "seeddesk: the installed session program did not say whether it can take over this login ({error:#}); this supervisor keeps it"
        ),
    }
}

fn restart_trial_restored(layout: &RuntimeLocations, token: u64) -> bool {
    match crate::launch::restart_trial::restore(layout.runtime_directory(), token) {
        Ok(restored) => restored,
        Err(error) => {
            eprintln!("seeddesk: account restart trial ended without a rollback acknowledgement: {error:#}");
            false
        }
    }
}

#[cfg(any(test, feature = "fault-injection"))]
fn fixture_build_identity(
    include_build: bool,
    ready: bool,
    read: impl FnOnce() -> Result<String>,
) -> Result<Option<String>> {
    if include_build && ready {
        read().map(Some)
    } else {
        Ok(None)
    }
}

#[cfg(feature = "fault-injection")]
pub(crate) fn fixture(operation: &str) -> Result<()> {
    use seeddesk::session_supervisor as supervisor_names;
    ensure!(
        unsafe { libc::geteuid() } != 0,
        "account supervision fixture runs as the account"
    );
    let layout = RuntimeLocations::from_host()?;
    ensure!(
        layout.uid() == unsafe { libc::geteuid() },
        "account supervision fixture needs a committed account layout"
    );
    match operation {
        "state" | "supervision" => {
            let scope = seeddesk::session_supervisor::recorded_login_scope()?;
            let state = seeddesk::session_supervisor::broker_state(layout.runtime_directory())?;
            let (uid, login) = seeddesk::session_supervisor::login(layout.runtime_directory())?;
            // Recovery observers must not ask the deliberately stopped broker
            // to answer. The switch observer separately verifies its build.
            let build = fixture_build_identity(operation == "state", state.ready, || {
                crate::generation::protocol::broker_build_identity(&layout)
            })?;
            println!(
                "{}",
                serde_json::json!({"token":state.token,"pid":state.pid,"ready":state.ready,
                "uid":uid,"login":login.id,"leader":login.leader,"leader_start":login.leader_start_ticks,
                "vt":login.vt,"scope":scope,"build":build})
            );
        }
        "duplicate" => {
            // A second supervisor started inside the login, with every
            // descriptor and name root gives the real one, must refuse
            // before it can take the socket or start a broker.
            let (_, login) = seeddesk::session_supervisor::login(layout.runtime_directory())?;
            let directory = fs::File::open("/")?;
            let null = fs::File::open("/dev/null")?;
            let mut command =
                seeddesk::spawner::ChildCommand::new(seeddesk::spawner::Program::path(
                    layout
                        .private_root()
                        .join("artifact/session/seeddesk-session"),
                ));
            command
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", layout.home())
                .env("XDG_RUNTIME_DIR", layout.xdg_runtime_directory())
                .env("SEEDDESK_RUNTIME_LAYOUT", "account-v1")
                .env(supervisor_names::SUPERVISOR_ENV, supervisor_names::CONSOLE)
                .env(
                    supervisor_names::DESCRIPTORS_ENV,
                    supervisor_names::DESCRIPTORS_VALUE,
                )
                .env(login_session::LOGIN_SESSION_ID_ENV, &login.id)
                .env(
                    login_session::LOGIN_SESSION_LEADER_ENV,
                    login.leader.to_string(),
                )
                .env(login_session::SESSION_VT_ENV, login.vt.to_string());
            for slot in [
                seeddesk::spawner::Slot::PRIVATE_TEMPORARY,
                seeddesk::spawner::Slot::MACHINE_TEMPORARY,
                seeddesk::spawner::Slot::MACHINE_X11,
            ] {
                command.inherit(directory.as_fd(), slot);
            }
            command.inherit(null.as_fd(), seeddesk::spawner::Slot::SESSION_GUARD);
            let mut prepared = command.prepare()?;
            prepared.command().stdin(std::process::Stdio::null());
            let output = prepared.output().context("start a second supervisor")?;
            drop(command);
            drop((directory, null));
            let error = String::from_utf8_lossy(&output.stderr);
            ensure!(
                !output.status.success()
                    && error.contains("this login already has its session supervisor"),
                "a second supervisor was not refused for its placement: {error}"
            );
            println!("duplicate refused");
        }
        _ => anyhow::bail!("unknown fixed account supervision fixture"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_leaves_the_next_broker_an_empty_launch_tree() {
        let group = tempfile::tempdir().unwrap();
        fs::create_dir_all(group.path().join("launch-1/inner")).unwrap();
        fs::create_dir(group.path().join("launch-2")).unwrap();
        remove_child_groups(group.path());
        assert_eq!(fs::read_dir(group.path()).unwrap().count(), 0);
        assert!(group.path().is_dir(), "the applications group itself stays");
    }

    #[test]
    fn an_ended_brokers_orphans_are_reaped_and_the_broker_is_left_to_its_wait() {
        // In a forked child, so the sweep sees no other test's children. It
        // calls only fork, pipe, read, write, prctl, waitid, waitpid and _exit.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0);
        if pid == 0 {
            let code = unsafe {
                let ended = |pid: i32, options: i32| {
                    let mut info: libc::siginfo_t = std::mem::zeroed();
                    libc::waitid(
                        libc::P_PID,
                        pid as _,
                        &raw mut info,
                        libc::WEXITED | options,
                    ) == 0
                        && info.si_pid() == pid
                };
                let mut pipe = [0; 2];
                libc::pipe(pipe.as_mut_ptr());
                libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0);
                // The broker: a direct child that ends and is left to its wait.
                let broker = libc::fork();
                if broker == 0 {
                    libc::_exit(0);
                }
                // A launch whose program its parent leaves to this subreaper.
                let parent = libc::fork();
                if parent == 0 {
                    let orphan = libc::fork();
                    if orphan == 0 {
                        let own = libc::getpid();
                        libc::write(pipe[1], (&raw const own).cast(), 4);
                        libc::_exit(0);
                    }
                    libc::_exit(0);
                }
                let mut orphan = 0_i32;
                let read = libc::read(pipe[0], (&raw mut orphan).cast(), 4);
                libc::waitpid(parent, std::ptr::null_mut(), 0);
                let waitable =
                    read == 4 && ended(broker, libc::WNOWAIT) && ended(orphan, libc::WNOWAIT);
                reap_orphans(Some(broker as u32));
                let orphan_reaped = !ended(orphan, libc::WNOHANG | libc::WNOWAIT);
                let broker_kept = ended(broker, libc::WNOHANG);
                reap_orphans(None);
                let mut info: libc::siginfo_t = std::mem::zeroed();
                let none_left =
                    libc::waitid(libc::P_ALL, 0, &raw mut info, libc::WEXITED | libc::WNOHANG) != 0;
                i32::from(!(waitable && orphan_reaped && broker_kept && none_left))
            };
            unsafe { libc::_exit(code) }
        }
        let mut status = 0;
        assert_eq!(unsafe { libc::waitpid(pid, &raw mut status, 0) }, pid);
        assert_eq!(status, 0, "the sweep reaped the broker or left an orphan");
    }
    #[test]
    fn a_handed_over_supervisor_reads_exactly_what_its_predecessor_wrote() {
        for locked in [false, true] {
            let value = handoff_value(locked);
            assert_eq!(
                handed_over(Some(std::ffi::OsStr::new(&value))).unwrap(),
                Some(locked)
            );
        }
        assert_eq!(handed_over(None).unwrap(), None);
        for refused in ["", "v1", "v1:", "v2:locked", "v1:locked\n", "locked"] {
            assert!(
                handed_over(Some(std::ffi::OsStr::new(refused))).is_err(),
                "{refused:?}"
            );
        }
        assert!(takes_over(HANDOFF_VERSIONS));
        assert!(takes_over("v1\n"));
        assert!(takes_over("v2\nv1\n"));
        assert!(!takes_over(""));
        assert!(!takes_over("v2\n"));
        assert!(!takes_over(
            "error: unexpected argument '--seeddesk-session-handoff' found\n"
        ));
        assert!(handoff_and_contract("v1\n", "1\n", 1));
        assert!(handoff_and_contract("v1\n", "2\n1\n", 1));
        assert!(!handoff_and_contract("v1\n", "2\n", 1));
        assert!(!handoff_and_contract("", "1\n", 1));
        assert_eq!(
            HANDOFF_VERSIONS.lines().count(),
            1,
            "one handoff version, answered one a line"
        );
    }

    #[test]
    fn only_an_absolute_single_line_checkout_is_used_to_find_a_kept_build() {
        assert_eq!(
            checkout_text("/home/account/SeedDesk\n").unwrap(),
            PathBuf::from("/home/account/SeedDesk")
        );
        for refused in [
            "",
            "/home/account/SeedDesk",
            "relative\n",
            "/a\n/b\n",
            "/a\0\n",
        ] {
            assert!(checkout_text(refused).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn only_a_replaced_session_program_is_handed_the_login() {
        let directory = tempfile::tempdir().unwrap();
        let other = directory.path().join("seeddesk-session");
        seeddesk_atomic_file::write(&other, b"another build").unwrap();
        assert!(installed_program_changed(&other).unwrap());
        let running = fs::read_link("/proc/self/exe").unwrap();
        assert!(!installed_program_changed(&running).unwrap());
        assert!(installed_program_changed(&directory.path().join("absent")).is_err());
    }

    #[test]
    fn supervision_observation_never_waits_for_the_broker_and_build_checks_stay_strict() {
        for (include_build, ready) in [(false, false), (false, true), (true, false)] {
            assert_eq!(
                fixture_build_identity(include_build, ready, || {
                    panic!("supervision or unready observation asked the broker to answer")
                })
                .unwrap(),
                None
            );
        }
        assert_eq!(
            fixture_build_identity(true, true, || Ok("requested-build".to_owned())).unwrap(),
            Some("requested-build".to_owned())
        );
        assert!(
            fixture_build_identity(true, true, || anyhow::bail!("broker query failed")).is_err()
        );
    }

    #[test]
    fn console_activation_follows_adoption_checks_and_never_steals_a_display_manager_login() {
        let events = std::cell::RefCell::new(Vec::new());
        for console in [true, false] {
            events.borrow_mut().clear();
            prepare_login_activation(
                console,
                || {
                    events.borrow_mut().push("verified");
                    Ok(())
                },
                || {
                    assert_eq!(*events.borrow(), ["verified"]);
                    events.borrow_mut().push("activated");
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(
                *events.borrow(),
                if console {
                    vec!["verified", "activated"]
                } else {
                    vec!["verified"]
                }
            );
        }
        for console in [true, false] {
            assert!(prepare_login_activation::<()>(
                console,
                || anyhow::bail!("adopted login changed"),
                || panic!("unverified login was activated"),
            )
            .is_err());
        }
        let error = prepare_login_activation(
            true,
            || Ok(()),
            || anyhow::bail!("logind refused the activation"),
        )
        .unwrap_err();
        assert!(error.to_string().contains("logind refused"));
    }

    #[test]
    fn recovery_bounds_fast_crashes_and_repeated_unready_starts_but_allows_isolated_failure() {
        let mut crashes = RecoveryPolicy::default();
        assert_eq!(
            crashes.failure(Duration::ZERO, true),
            Some(Duration::from_millis(250))
        );
        assert_eq!(
            crashes.failure(Duration::from_secs(1), true),
            Some(Duration::from_secs(1))
        );
        assert_eq!(crashes.failure(Duration::from_secs(2), true), None);
        let mut startup = RecoveryPolicy::default();
        assert!(startup.failure(Duration::ZERO, false).is_some());
        assert!(startup.failure(FAILURE_WINDOW, false).is_some());
        assert!(startup.failure(FAILURE_WINDOW * 2, false).is_none());
        let mut interrupted = RecoveryPolicy::default();
        assert!(interrupted.failure(Duration::ZERO, false).is_some());
        assert!(interrupted.failure(FAILURE_WINDOW, false).is_some());
        interrupted.reached_readiness();
        assert!(interrupted.failure(FAILURE_WINDOW * 2, false).is_some());
        let mut isolated = RecoveryPolicy::default();
        for time in [Duration::ZERO, FAILURE_WINDOW, FAILURE_WINDOW * 2] {
            assert_eq!(
                isolated.failure(time, true),
                Some(Duration::from_millis(250))
            );
        }
    }
    #[test]
    fn a_signal_or_clean_status_without_a_session_logout_marker_recovers_locked() {
        assert_eq!(
            exit_duty(true, false, Some(7), None, true),
            ExitDuty::Logout
        );
        assert_eq!(
            exit_duty(true, false, None, None, false),
            ExitDuty::Recover { locked: true }
        );
        assert_eq!(
            exit_duty(false, false, None, None, true),
            ExitDuty::Recover { locked: true }
        );
        assert_eq!(
            exit_duty(true, true, None, None, true),
            ExitDuty::Recover { locked: true }
        );
        assert_eq!(pulses(b"STOPPING=1\nSEEDDESK_LOGOUT=1"), [Pulse::Logout]);
        for marker in [
            b"SEEDDESK_LOGOUT=1".as_slice(),
            b"STOPPING=1\nSEEDDESK_LOGOUT=0",
            b"STOPPING=1\nSEEDDESK_LOGOUT=1\nWATCHDOG=1",
        ] {
            assert!(!pulses(marker).contains(&Pulse::Logout));
        }
    }
    #[test]
    fn account_broker_launch_clears_caller_paths_and_binds_layout_login_and_readiness() {
        let home = tempfile::tempdir().unwrap();
        let layout = RuntimeLocations::test_account(1000, home.path());
        let identity = super::super::identity::SessionIdentity {
            user: "fixed".into(),
            uid: 1000,
            gid: 1000,
            home: home.path().to_owned(),
        };
        let login = LoginSession {
            id: "7".into(),
            leader: 42,
            leader_start_ticks: 88,
            vt: 9,
            greeter_seat: Some("/org/freedesktop/DisplayManager/Seat0".into()),
        };
        // The fixed entry supplies checkout provenance. This test build's
        // builder can inspect its full environment without executing anything.
        let command = empty_program_folders_and_build_broker_command(
            &layout,
            &identity,
            &login,
            Path::new("/run/user/1000/seeddesk/notify"),
            true,
            "0123456789abcdef0123456789abcdef",
            Path::new("/home/fixed/checkout"),
            None,
        )
        .unwrap();
        assert_eq!(
            Path::new(command.get_program()),
            layout.resolve(locations::BROKER_PATH)
        );
        let env: std::collections::BTreeMap<_, _> = command
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().to_string(),
                    v.unwrap().to_string_lossy().to_string(),
                )
            })
            .collect();
        assert_eq!(
            env["XDG_RUNTIME_DIR"],
            layout.xdg_runtime_directory().to_string_lossy()
        );
        assert_eq!(env["SEEDDESK_RUNTIME_LAYOUT"], "account-v1");
        assert_eq!(env["RUST_LOG"], "seeddesk=info,warn");
        assert_eq!(env["SEEDDESK_RECOVERY_LOCKED"], "1");
        assert_eq!(env["SEEDDESK_LOGIN_SESSION_LEADER_START"], "88");
        assert_eq!(
            env[login_session::DISPLAY_MANAGER_SEAT_ENV],
            "/org/freedesktop/DisplayManager/Seat0"
        );
        assert_eq!(
            env["SEEDDESK_DESKTOP_WORKER"],
            layout
                .resolve(locations::DESKTOP_WORKER_PATH)
                .to_string_lossy()
        );
        assert_eq!(command.get_current_dir(), Some(identity.home.as_path()));
        assert!(!env.contains_key("LD_PRELOAD"));
    }
    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
    }

    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    /// A candidate snapshot a crash after a reload leaves behind: its
    /// `applications/` sealed 0500 inside a 0711 folder, as the generation
    /// worker seals it, with a link to `outside` among its contents.
    fn sealed_leftover_snapshot(snapshots: &Path, outside: &Path) {
        let leftover = snapshots.join("candidate-0123-4567");
        let applications = leftover.join("applications");
        fs::create_dir_all(&applications).unwrap();
        seeddesk_atomic_file::write(applications.join("app"), b"program").unwrap();
        std::os::unix::fs::symlink(outside, leftover.join("outside-link")).unwrap();
        set_mode(&applications, 0o500);
        set_mode(&leftover, 0o711);
    }

    fn sealed_outside(root: &Path) -> PathBuf {
        let outside = root.join("outside");
        fs::create_dir(&outside).unwrap();
        seeddesk_atomic_file::write(outside.join("personal"), b"kept").unwrap();
        set_mode(&outside, 0o500);
        outside
    }

    fn assert_outside_untouched(outside: &Path) {
        assert_eq!(mode(outside), 0o500);
        assert_eq!(fs::read(outside.join("personal")).unwrap(), b"kept");
        // Let the temporary folder go.
        set_mode(outside, 0o700);
    }

    #[test]
    fn emptying_the_program_folders_removes_sealed_leftovers_and_never_follows_a_link() {
        let root = tempfile::tempdir().unwrap();
        let outside = sealed_outside(root.path());
        let active = root.path().join("active-applications");
        let snapshots = root.path().join("generation-snapshots");
        fs::create_dir(&active).unwrap();
        fs::create_dir(&snapshots).unwrap();
        set_mode(&active, 0o700);
        set_mode(&snapshots, 0o711);
        let generation = active.join("generation-build-0123");
        fs::create_dir(&generation).unwrap();
        seeddesk_atomic_file::write(generation.join("app"), b"program").unwrap();
        seeddesk_atomic_file::write(active.join("stray"), b"file").unwrap();
        std::os::unix::fs::symlink(&outside, active.join("outside-link")).unwrap();
        sealed_leftover_snapshot(&snapshots, &outside);

        empty_managed_folders(&active, &snapshots);

        for (folder, expected) in [(&active, 0o700), (&snapshots, 0o711)] {
            assert_eq!(mode(folder), expected);
            assert_eq!(
                fs::read_dir(folder).unwrap().count(),
                0,
                "{}",
                folder.display()
            );
        }
        assert_outside_untouched(&outside);
    }

    #[test]
    fn a_program_folder_that_is_a_link_or_missing_is_left_alone() {
        let root = tempfile::tempdir().unwrap();
        let outside = sealed_outside(root.path());
        let active = root.path().join("active-applications");
        std::os::unix::fs::symlink(&outside, &active).unwrap();
        empty_managed_folders(&active, &root.path().join("missing"));
        assert!(fs::symlink_metadata(&active)
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(!root.path().join("missing").exists());
        assert_outside_untouched(&outside);
    }

    #[test]
    fn building_a_broker_command_empties_both_program_folders_first() {
        let home = tempfile::tempdir().unwrap();
        let layout = RuntimeLocations::test_account(1000, home.path());
        let active = layout.resolve(locations::ACTIVE_APPLICATIONS_DIRECTORY);
        let snapshots = layout.resolve(locations::GENERATION_SNAPSHOTS_DIRECTORY);
        fs::create_dir_all(active.join("generation-build-0123")).unwrap();
        fs::create_dir_all(&snapshots).unwrap();
        let outside = sealed_outside(home.path());
        sealed_leftover_snapshot(&snapshots, &outside);
        let identity = super::super::identity::SessionIdentity {
            user: "fixed".into(),
            uid: 1000,
            gid: 1000,
            home: home.path().to_owned(),
        };
        let login = LoginSession {
            id: "7".into(),
            leader: 42,
            leader_start_ticks: 88,
            vt: 9,
            greeter_seat: None,
        };
        let command = empty_program_folders_and_build_broker_command(
            &layout,
            &identity,
            &login,
            Path::new("/run/user/1000/seeddesk/notify"),
            false,
            "0123456789abcdef0123456789abcdef",
            Path::new("/home/fixed/checkout"),
            None,
        )
        .unwrap();
        assert_eq!(
            Path::new(command.get_program()),
            layout.resolve(locations::BROKER_PATH)
        );
        for folder in [&active, &snapshots] {
            assert!(folder.is_dir(), "{}", folder.display());
            assert_eq!(
                fs::read_dir(folder).unwrap().count(),
                0,
                "{}",
                folder.display()
            );
        }
        assert_outside_untouched(&outside);
    }

    #[test]
    fn only_a_broker_that_found_no_room_makes_the_stop_notice_name_a_full_disk() {
        use std::os::unix::process::ExitStatusExt;
        let full_disk = recovery_stopped_reason(std::process::ExitStatus::from_raw(
            seeddesk::BROKER_EXIT_NO_ROOM << 8,
        ));
        assert!(full_disk.contains("the disk that holds your home folder is full"));
        for status in [1 << 8, libc::SIGABRT, 0] {
            let reason = recovery_stopped_reason(std::process::ExitStatus::from_raw(status));
            assert!(
                reason.starts_with("SeedDesk stopped after repeated desktop failures."),
                "{status}: {reason}"
            );
        }
    }

    #[test]
    fn readiness_and_watchdog_have_distinct_deadlines_and_duplicate_ready_cannot_extend_them() {
        let at = |seconds| Elapsed {
            wall: Duration::from_secs(seconds),
            free: Duration::from_secs(seconds),
        };
        let mut policy = Supervision::new(Duration::from_secs(30));
        assert!(!policy.receive(at(1), Pulse::Watchdog));
        assert_eq!(policy.deadline, READY_TIMEOUT);
        assert!(policy.receive(at(2), Pulse::Ready));
        assert!(!policy.receive(at(10), Pulse::Ready));
        assert_eq!(policy.deadline, Duration::from_secs(32));
        assert!(policy.receive(at(20), Pulse::Watchdog));
        assert_eq!(policy.deadline, Duration::from_secs(50));
        assert!(!policy.receive(at(50), Pulse::Watchdog));
        let mut startup = Supervision::new(WATCHDOG_TIMEOUT);
        assert!(!startup.receive(at(READY_TIMEOUT.as_secs()), Pulse::Ready));
        assert!(!startup.ready);
    }

    /// One broker's supervision, driven second by second with the busy time
    /// its group's pressure files and the guest's steal would report.
    struct Supervised {
        start: std::time::Instant,
        now: Duration,
        busy: [u64; 4],
        clock: FreeTime,
        supervision: Supervision,
    }
    impl Supervised {
        fn start() -> Self {
            let start = WATCH.now();
            Self {
                start,
                now: Duration::ZERO,
                busy: [0; 4],
                clock: FreeTime::start(start, Some(free_time::Busy::of_group([0; 4]))),
                supervision: Supervision::new(WATCHDOG_TIMEOUT),
            }
        }
        /// Advances `seconds`; each second applies `waits` in ms for [CPU, disk, memory, host
        /// steal].
        /// Returns (Elapsed, deadline_passed) at each second.
        fn pass(&mut self, seconds: u64, waits: [u64; 4]) -> Vec<(Elapsed, bool)> {
            (0..seconds)
                .map(|_| {
                    self.now += Duration::from_secs(1);
                    for (total, wait) in self.busy.iter_mut().zip(waits) {
                        *total += wait * 1000;
                    }
                    let elapsed = self.clock.observe(
                        self.start + self.now,
                        Some(free_time::Busy::of_group(self.busy)),
                    );
                    (elapsed, self.supervision.expired(elapsed))
                })
                .collect()
        }
    }

    #[test]
    fn a_held_supervision_looks_on_a_real_cadence_while_its_clock_stands() {
        let just_before = Duration::from_micros(500);
        assert_eq!(standing_look(Some(just_before), true), Some(STANDING_LOOK));
        // Moving (or real): the time left; standing exactly on a deadline
        // has passed it, which `expired` and `kill_due` answer at once.
        assert_eq!(standing_look(Some(just_before), false), Some(just_before));
        assert_eq!(standing_look(None, true), None);
        let mut supervision = Supervision::new(WATCHDOG_TIMEOUT);
        let at = |seconds| Elapsed {
            wall: Duration::from_secs(seconds),
            free: Duration::from_secs(seconds),
        };
        assert!(supervision.expired(at(READY_TIMEOUT.as_secs())));
        supervision.ending(at(20), ABORT_GRACE);
        assert!(supervision.kill_due(at(22)));
    }

    #[test]
    fn a_held_supervision_counts_a_move_in_full_on_a_busy_machine_and_kills_after_a_second() {
        // Held test clock freezes supervision while real time passes on a 100%-busy guest: a 31 s
        // clock move triggers the watchdog in full, and a second move past abort grace triggers
        // SIGKILL.
        let start = WATCH.now();
        let busy_all_along =
            |seconds: u64| Some(free_time::Busy::of_group([seconds * 1_000_000, 0, 0, 0]));
        let mut clock = FreeTime::start(start, judged(true, busy_all_along(0)));
        let mut supervision = Supervision::new(WATCHDOG_TIMEOUT);
        assert!(supervision.receive(
            clock.observe(start, judged(true, busy_all_along(1))),
            Pulse::Ready
        ));
        let elapsed = clock.observe(start, judged(true, busy_all_along(600)));
        assert!(!supervision.expired(elapsed));
        let moved = start + Duration::from_secs(31);
        let elapsed = clock.observe(moved, judged(true, busy_all_along(631)));
        assert_eq!(elapsed.free, Duration::from_secs(31));
        assert!(
            supervision.expired(elapsed),
            "a held watchdog fires on a move"
        );
        supervision.ending(elapsed, ABORT_GRACE);
        assert!(!supervision.kill_due(elapsed));
        assert!(!supervision.kill_due(clock.observe(moved, judged(true, busy_all_along(900)))));
        let elapsed = clock.observe(
            moved + Duration::from_secs(3),
            judged(true, busy_all_along(903)),
        );
        assert!(supervision.kill_due(elapsed));
        // Not held, the same busy guest would have held the broker back.
        let mut clock = FreeTime::start(start, judged(false, busy_all_along(0)));
        let mut supervision = Supervision::new(WATCHDOG_TIMEOUT);
        assert!(supervision.receive(
            clock.observe(start, judged(false, busy_all_along(0))),
            Pulse::Ready
        ));
        let elapsed = clock.observe(moved, judged(false, busy_all_along(31)));
        assert!(!supervision.expired(elapsed));
    }

    #[test]
    fn a_broker_the_busy_machine_holds_back_is_never_ended_for_its_slow_start() {
        // Models observed guest slowdowns (14 s disk-starved phase, 21 s readiness, 12.3 s graphics
        // while host compiled) where the group waited on disk, CPU, or host steal 9/10ths of every
        // second.
        let mut broker = Supervised::start();
        for waits in [
            [0, 900, 0, 0],
            [900, 0, 0, 0],
            [0, 0, 0, 900],
            [300, 900, 600, 0],
        ] {
            let seen = broker.pass(15, waits);
            assert!(
                seen.iter().all(|(_, expired)| !expired),
                "the broker was ended while its group waited for the machine: {seen:?}"
            );
        }
        let elapsed = broker.clock.elapsed();
        assert_eq!(elapsed.wall, Duration::from_secs(60));
        assert!(broker.supervision.receive(elapsed, Pulse::Ready));
        assert!(broker.supervision.ready);
    }

    #[test]
    fn a_broker_that_shows_no_wait_for_the_machine_is_ended_after_twenty_seconds() {
        // Deadlocked or waiting for a peer that never answers: its group
        // waits for nothing the machine owes it, whatever runs beside it.
        let mut hung = Supervised::start();
        let seen = hung.pass(20, [0; 4]);
        assert!(seen[..19].iter().all(|(_, expired)| !expired));
        assert_eq!(
            seen[19],
            (
                Elapsed {
                    wall: READY_TIMEOUT,
                    free: READY_TIMEOUT
                },
                true
            )
        );
        // Spinning: the group runs and waits for nothing either.
        let mut spinning = Supervised::start();
        assert!(spinning.pass(20, [0; 4]).last().unwrap().1);
        let mut half = Supervised::start();
        let seen = half.pass(40, [500, 0, 0, 0]);
        assert!(seen[..39].iter().all(|(_, expired)| !expired));
        assert!(seen[39].1);
    }

    #[test]
    fn a_ready_broker_the_busy_machine_holds_back_is_not_restarted_for_late_pulses() {
        // Desktop watchdog pulses come from a timer loop and arrive late under 90% contention;
        // restarting on wall time would kill the user's desktop and every program in it just for
        // being slow.
        let mut broker = Supervised::start();
        broker.pass(5, [0; 4]);
        assert!(broker
            .supervision
            .receive(broker.clock.elapsed(), Pulse::Ready));
        for waits in [[900, 0, 0, 0], [0, 900, 0, 0], [0, 0, 0, 900]] {
            let seen = broker.pass(30, waits);
            assert!(
                seen.iter().all(|(_, expired)| !expired),
                "a held-back desktop was restarted: {seen:?}"
            );
        }
        assert!(broker
            .supervision
            .receive(broker.clock.elapsed(), Pulse::Watchdog));
        let seen = broker.pass(30, [0; 4]);
        assert!(seen[..29].iter().all(|(_, expired)| !expired));
        assert!(seen[29].1);
    }

    #[test]
    fn an_ended_broker_keeps_its_grace_while_the_machine_holds_it() {
        // A broker given SIGABRT was once killed two seconds later while it
        // wrote its core under load, and the core was lost.
        let mut broker = Supervised::start();
        broker.pass(20, [0; 4]);
        let elapsed = broker.clock.elapsed();
        assert!(broker.supervision.expired(elapsed));
        broker.supervision.ending(elapsed, ABORT_GRACE);
        for (elapsed, _) in broker.pass(10, [0, 900, 0, 0]) {
            assert!(
                !broker.supervision.kill_due(elapsed),
                "killed while writing its report on a busy machine at {elapsed:?}"
            );
        }
        let due: Vec<bool> = broker
            .pass(2, [0; 4])
            .into_iter()
            .map(|(elapsed, _)| broker.supervision.kill_due(elapsed))
            .collect();
        assert_eq!(due, [true, false]);
    }

    #[test]
    fn the_supervisor_looks_again_no_later_than_a_deadline_could_pass() {
        let mut broker = Supervised::start();
        let (elapsed, _) = broker.pass(5, [0, 500, 0, 0])[4];
        let look = broker.supervision.next_look(elapsed, true).unwrap();
        assert_eq!(
            look,
            READY_TIMEOUT - broker.supervision.measure(elapsed),
            "free time runs at most as fast as the wall"
        );
        assert!(look <= READY_TIMEOUT - elapsed.free);
        broker.supervision.ending(elapsed, ABORT_GRACE);
        assert_eq!(
            broker.supervision.next_look(elapsed, false),
            Some(ABORT_GRACE)
        );
    }
    #[test]
    fn notify_accepts_only_complete_standard_pulses() {
        assert_eq!(
            pulses(b"STATUS=up\nREADY=1\nWATCHDOG=1\n"),
            vec![Pulse::Ready, Pulse::Watchdog]
        );
        assert!(pulses(b"READY=0\nWATCHDOG=0\nNOTREADY=1\nREADY=1 extra").is_empty());
    }
    #[test]
    fn only_a_confirmed_orderly_restart_preserves_an_unlocked_session() {
        for locked in [false, true] {
            assert_eq!(
                exit_duty(true, false, Some(7), Some((7, locked)), false),
                ExitDuty::Recover { locked }
            );
            for (success, failed, proof) in [
                (false, false, Some((7, locked))),
                (true, true, Some((7, locked))),
                (true, false, None),
                (true, false, Some((8, locked))),
            ] {
                assert_eq!(
                    exit_duty(success, failed, Some(7), proof, false),
                    ExitDuty::Recover { locked: true }
                );
            }
        }
        assert_eq!(exit_duty(true, false, None, None, true), ExitDuty::Logout);
        assert_eq!(
            exit_duty(false, false, None, Some((7, false)), false),
            ExitDuty::Recover { locked: true }
        );
    }
    #[test]
    fn exit_report_requests_follow_authenticated_logout_and_restart_proof() {
        for (success, failed, nonce, stopped, logout, report) in [
            (true, false, None, None, true, false),
            (true, false, Some(7), Some((7, false)), false, false),
            (true, false, Some(7), None, false, true),
            (true, false, Some(7), Some((8, false)), false, true),
            (true, false, None, None, false, true),
            (false, false, None, None, true, true),
            (true, true, Some(7), Some((7, false)), false, true),
        ] {
            let duty = exit_duty(success, failed, nonce, stopped, logout);
            assert_eq!(
                exit_report_required(&duty, orderly_restart(success, failed, nonce, stopped)),
                report
            );
        }
    }
    #[test]
    fn final_lock_confirmation_is_complete_and_bound_to_a_restart_nonce() {
        assert_eq!(
            pulses(b"STOPPING=1\nSEEDDESK_RESTART_NONCE=7\nSEEDDESK_LOCKED=1"),
            vec![Pulse::Stopped {
                nonce: 7,
                locked: true
            }]
        );
        for message in [
            b"STOPPING=1\nSEEDDESK_LOCKED=0".as_slice(),
            b"STOPPING=1\nSEEDDESK_RESTART_NONCE=0\nSEEDDESK_LOCKED=0",
            b"STOPPING=1\nSEEDDESK_RESTART_NONCE=7\nSEEDDESK_LOCKED=0\nSEEDDESK_LOCKED=1",
        ] {
            assert!(pulses(message).is_empty());
        }
    }
    #[test]
    fn notifications_are_bound_to_the_kernel_sender_and_cleaned_up() {
        let root = tempfile::tempdir().unwrap();
        let notification = Notification::open(root.path()).unwrap();
        let path = notification.path.clone();
        let sender = UnixDatagram::unbound().unwrap();
        sender.send_to(b"READY=1", &path).unwrap();
        assert_eq!(
            notification
                .receive(std::process::id() + 1, unsafe { libc::geteuid() })
                .unwrap(),
            Some(vec![])
        );
        sender.send_to(b"READY=1", &path).unwrap();
        assert_eq!(
            notification
                .receive(std::process::id(), unsafe { libc::geteuid() })
                .unwrap(),
            Some(vec![Pulse::Ready])
        );
        drop(notification);
        assert!(!path.exists());
    }

    #[test]
    fn end_programs_requires_positive_empty_or_absent_confirmation() {
        let root = tempfile::tempdir().unwrap();

        let absent = root.path().join("absent-group");
        end_programs_with(
            &absent,
            |_| panic!("absent group should not be signalled"),
            |_| panic!("absent group should not wait"),
            |_| panic!("absent group should not be killed"),
        )
        .unwrap();

        // Non-NotFound inspection error (ENOTDIR via regular-file parent) is
        // never swallowed like Path::exists() would.
        let blocker = root.path().join("not-a-dir");
        seeddesk_atomic_file::write(&blocker, b"x").unwrap();
        let blocked = blocker.join("child");
        assert!(!blocked.exists());
        let error = end_programs_with(
            &blocked,
            |_| panic!("uninspectable group should not be signalled"),
            |_| panic!("uninspectable group should not wait"),
            |_| panic!("uninspectable group should not be killed"),
        )
        .unwrap_err();
        assert!(
            matches!(error, GroupCleanupError::Inspect { .. }),
            "{error:?}"
        );

        let error = end_programs_with(
            &blocker,
            |_| panic!("non-directory should not be signalled"),
            |_| panic!("non-directory should not wait"),
            |_| panic!("non-directory should not be killed"),
        )
        .unwrap_err();
        assert!(
            matches!(error, GroupCleanupError::NotDirectory { .. }),
            "{error:?}"
        );

        let group = root.path().join("seeddesk-generation");
        fs::create_dir(&group).unwrap();

        let signalled = std::cell::Cell::new(false);
        end_programs_with(
            &group,
            |_| signalled.set(true),
            |_| Ok(true),
            |_| panic!("already-empty group should not require cgroup.kill"),
        )
        .unwrap();
        assert!(signalled.get());

        seeddesk_atomic_file::write(group.join("cgroup.events"), b"populated 0\nfrozen 0\n")
            .unwrap();
        end_programs(&group, Duration::from_secs(1)).unwrap();

        end_programs_with(&group, |_| {}, |_| Ok(false), |_| Ok(true)).unwrap();

        let error = end_programs_with(&group, |_| {}, |_| Ok(false), |_| Ok(false)).unwrap_err();
        assert!(
            matches!(error, GroupCleanupError::StillPopulated { .. }),
            "{error:?}"
        );

        let error = end_programs_with(
            &group,
            |_| {},
            |_| Ok(false),
            |_| Err(io::Error::new(io::ErrorKind::PermissionDenied, "denied")),
        )
        .unwrap_err();
        assert!(matches!(error, GroupCleanupError::End { .. }), "{error:?}");

        // NotFound from kill_group while the group directory still exists
        // (e.g., missing cgroup.kill or cgroup.events) is NOT treated as empty.
        let error = end_programs_with(
            &group,
            |_| {},
            |_| Ok(false),
            |_| {
                Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "missing cgroup.kill",
                ))
            },
        )
        .unwrap_err();
        assert!(matches!(error, GroupCleanupError::End { .. }), "{error:?}");

        // NotFound from kill_group after the group directory concurrently
        // vanished IS positively confirmed absent.
        let vanishing = root.path().join("vanishing");
        fs::create_dir(&vanishing).unwrap();
        end_programs_with(
            &vanishing,
            |_| {},
            |_| Ok(false),
            |path| {
                fs::remove_dir(path).unwrap();
                Err(io::Error::new(io::ErrorKind::NotFound, "gone"))
            },
        )
        .unwrap();

        // Non-root permission-denied on parent directory also yields Inspect.
        if unsafe { libc::geteuid() } != 0 {
            use std::os::unix::fs::PermissionsExt;
            let locked_parent = root.path().join("no-search");
            fs::create_dir(&locked_parent).unwrap();
            let hidden = locked_parent.join("seeddesk-generation");
            fs::create_dir(&hidden).unwrap();
            fs::set_permissions(&locked_parent, fs::Permissions::from_mode(0o000)).unwrap();
            let result = end_programs_with(
                &hidden,
                |_| panic!("inaccessible group should not be signalled"),
                |_| panic!("inaccessible group should not wait"),
                |_| panic!("inaccessible group should not be killed"),
            );
            fs::set_permissions(&locked_parent, fs::Permissions::from_mode(0o700)).unwrap();
            let error = result.unwrap_err();
            assert!(
                matches!(error, GroupCleanupError::Inspect { .. }),
                "{error:?}"
            );
        }
    }

    #[test]
    fn recover_programs_reports_failures_and_cleanup_barrier_blocks_replacement_spawn() {
        let root = tempfile::tempdir().unwrap();
        let delegated = root.path().join("seeddesk");

        // When broker group cleanup fails, applications cleanup and orphan
        // reaping still run, and recover_programs returns Err.
        let visited = std::cell::RefCell::new(Vec::new());
        let removed_children = std::cell::Cell::new(false);
        let reaped = std::cell::Cell::new(false);
        let error = recover_programs_with(
            &delegated,
            |group| {
                let name = group.file_name().unwrap().to_string_lossy().into_owned();
                visited.borrow_mut().push(name.clone());
                if name == BROKER_GROUP {
                    Err(GroupCleanupError::StillPopulated {
                        group: group.to_path_buf(),
                    })
                } else {
                    Ok(())
                }
            },
            |_| removed_children.set(true),
            || reaped.set(true),
        )
        .unwrap_err();
        assert_eq!(*visited.borrow(), [BROKER_GROUP, APPLICATIONS_GROUP]);
        assert!(removed_children.get());
        assert!(reaped.get());
        assert_eq!(error.failures.len(), 1);
        assert!(error.to_string().contains("did not empty in time"));

        let events = std::cell::RefCell::new(Vec::new());
        let mut replacement_spawned = false;
        let blocked = enforce_cleanup_barrier(
            Err(error),
            false,
            |orderly, _| {
                assert!(!orderly);
                events.borrow_mut().push("rollback_trial");
            },
            |_| {
                events.borrow_mut().push("abort_supervision");
            },
        );
        if blocked.is_ok() {
            replacement_spawned = true;
        }
        assert!(blocked.is_err());
        assert!(!replacement_spawned);
        assert_eq!(*events.borrow(), ["rollback_trial", "abort_supervision"]);

        let ok = recover_programs_with(&delegated, |_| Ok(()), |_| {}, || {});
        enforce_cleanup_barrier(
            ok,
            true,
            |_, _| panic!("healthy cleanup must not roll back trial"),
            |_| panic!("healthy cleanup must not abort supervision"),
        )
        .unwrap();
    }

    #[test]
    fn serve_answers_login_contract_and_recorder_command_uses_trusted_controller() {
        use std::io::{Read, Write};
        use std::os::unix::net::UnixStream;
        let runtime = tempfile::tempdir().unwrap();
        let listener = seeddesk::session_supervisor::Listener::bind(runtime.path()).unwrap();
        let login = seeddesk::session_supervisor::Login {
            uid: unsafe { libc::geteuid() },
            id: "1".into(),
            leader: 100,
            vt: 9,
            greeter_seat: None,
        };
        let server = SupervisorServer::start(listener, login, 7).unwrap();
        let mut client = UnixStream::connect(
            runtime
                .path()
                .join(seeddesk::session_supervisor::SOCKET_NAME),
        )
        .unwrap();
        client.write_all(&[4]).unwrap();
        let mut reply = Vec::new();
        client.read_to_end(&mut reply).unwrap();
        assert_eq!(reply, [0, 7, 0, 0, 0]);
        drop(server);

        let home = tempfile::tempdir().unwrap();
        let uid = unsafe { libc::geteuid() };
        let layout = RuntimeLocations::test_account(uid, home.path());
        let identity = super::super::identity::SessionIdentity {
            user: "seedtest".into(),
            uid,
            gid: uid,
            home: home.path().to_path_buf(),
        };
        assert!(ready_build_recorder_command(
            &layout,
            &identity,
            None,
            &seeddesk::saved_builds::CurrentRootState::Absent
        )
        .is_none());
        assert!(ready_build_recorder_command(
            &layout,
            &identity,
            Some("0123456789abcdef0123456789abcdef"),
            &seeddesk::saved_builds::CurrentRootState::Pending
        )
        .is_none());
        assert!(ready_build_recorder_command(
            &layout,
            &identity,
            Some("0123456789abcdef0123456789abcdef"),
            &seeddesk::saved_builds::CurrentRootState::Unverified("corrupt".into())
        )
        .is_none());
        let root_id = "a".repeat(64);
        let command = ready_build_recorder_command(
            &layout,
            &identity,
            Some("0123456789abcdef0123456789abcdef"),
            &seeddesk::saved_builds::CurrentRootState::Valid(root_id.clone()),
        )
        .unwrap();
        assert_eq!(
            command.get_program(),
            layout.resolve(locations::TRUSTED_CONTROLLER_PATH)
        );
        let args: Vec<_> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            [
                "record-ready-build",
                "--expected-artifact-nonce",
                "0123456789abcdef0123456789abcdef",
                "--root-state-id",
                root_id.as_str(),
            ]
        );
        let env_keys: Vec<_> = command
            .get_envs()
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect();
        assert!(!env_keys.iter().any(|k| k == "SEEDDESK_SESSION_SUPERVISOR"));
        assert!(!env_keys.iter().any(|k| k == "SEEDDESK_SESSION_DESCRIPTORS"));
    }

    fn query_supervisor_socket_bytes(socket_path: &Path, payload: &[u8]) -> Vec<u8> {
        use std::io::{Read, Write};
        use std::os::unix::net::UnixStream;
        let mut client = UnixStream::connect(socket_path).unwrap();
        client.write_all(payload).unwrap();
        let mut reply = Vec::new();
        client.read_to_end(&mut reply).unwrap();
        reply
    }

    fn query_supervisor_socket(socket_path: &Path, opcode: u8) -> Vec<u8> {
        query_supervisor_socket_bytes(socket_path, &[opcode])
    }

    fn decode_state_reply(bytes: &[u8]) -> seeddesk::session_supervisor::BrokerState {
        assert_eq!(bytes.len(), 1 + 8 + 4 + 1 + 4 + 8, "{bytes:?}");
        assert_eq!(bytes[0], 0, "expected ok state reply: {bytes:?}");
        seeddesk::session_supervisor::BrokerState {
            token: u64::from_le_bytes(bytes[1..9].try_into().unwrap()),
            pid: u32::from_le_bytes(bytes[9..13].try_into().unwrap()),
            ready: bytes[13] == 1,
            restart_pid: u32::from_le_bytes(bytes[14..18].try_into().unwrap()),
            restart_nonce: u64::from_le_bytes(bytes[18..26].try_into().unwrap()),
        }
    }

    fn decode_error_reply(bytes: &[u8]) -> String {
        assert!(bytes.len() >= 5 && bytes[0] == 1, "{bytes:?}");
        let len = u32::from_le_bytes(bytes[1..5].try_into().unwrap()) as usize;
        assert_eq!(bytes.len(), 5 + len, "{bytes:?}");
        String::from_utf8(bytes[5..].to_vec()).unwrap()
    }

    fn decode_restarting_reply(bytes: &[u8]) -> u64 {
        assert_eq!(bytes.len(), 9, "{bytes:?}");
        assert_eq!(bytes[0], 0, "{bytes:?}");
        u64::from_le_bytes(bytes[1..9].try_into().unwrap())
    }

    struct TestChild(Option<std::process::Child>);

    impl TestChild {
        fn new(child: std::process::Child) -> Self {
            Self(Some(child))
        }

        fn as_ref(&self) -> &std::process::Child {
            self.0.as_ref().unwrap()
        }

        fn as_mut(&mut self) -> &mut std::process::Child {
            self.0.as_mut().unwrap()
        }

        fn wait(mut self) -> std::process::ExitStatus {
            self.0.take().unwrap().wait().unwrap()
        }
    }

    impl Drop for TestChild {
        fn drop(&mut self) {
            if let Some(mut child) = self.0.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    fn spawn_blocking_child() -> TestChild {
        TestChild::new(
            Command::new("/bin/cat")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap(),
        )
    }

    #[test]
    fn broker_command_applies_ephemeral_log_filter_and_resets_to_default() {
        let home = tempfile::tempdir().unwrap();
        let layout = RuntimeLocations::test_account(1000, home.path());
        let identity = super::super::identity::SessionIdentity {
            user: "fixed".into(),
            uid: 1000,
            gid: 1000,
            home: home.path().to_owned(),
        };
        let login = LoginSession {
            id: "7".into(),
            leader: 42,
            leader_start_ticks: 88,
            vt: 9,
            greeter_seat: None,
        };
        let rust_log_for = |filter: Option<&str>| {
            let command = empty_program_folders_and_build_broker_command(
                &layout,
                &identity,
                &login,
                Path::new("/run/user/1000/seeddesk/notify"),
                false,
                "0123456789abcdef0123456789abcdef",
                Path::new("/home/fixed/checkout"),
                filter,
            )
            .unwrap();
            command
                .get_envs()
                .find(|(key, _)| *key == "RUST_LOG")
                .and_then(|(_, value)| value)
                .unwrap()
                .to_string_lossy()
                .into_owned()
        };

        assert_eq!(rust_log_for(None), "seeddesk=info,warn");
        // Keep the filter target synthetic: this file uses derives, so the
        // standing-closure walk reads string literals conservatively and a
        // real broker-only module path here would bind the controller to it.
        let override_filter = "seeddesk::example_target::sub_target::leaf=debug,seeddesk=info,warn";
        assert_eq!(rust_log_for(Some(override_filter)), override_filter);
        // Omitting the override on a later restart resets cleanly to the default.
        assert_eq!(rust_log_for(None), "seeddesk=info,warn");

        // Malformed directives are refused rather than injected into RUST_LOG.
        assert!(empty_program_folders_and_build_broker_command(
            &layout,
            &identity,
            &login,
            Path::new("/run/user/1000/seeddesk/notify"),
            false,
            "0123456789abcdef0123456789abcdef",
            Path::new("/home/fixed/checkout"),
            Some("seeddesk=bogus"),
        )
        .is_err());

        // Only confirmed orderly restarts carry an ephemeral log_filter forward.
        assert_eq!(
            next_spawn_log_filter(true, Some("seeddesk=debug,warn".into())),
            Some("seeddesk=debug,warn".into())
        );
        assert_eq!(next_spawn_log_filter(true, None), None);
        assert_eq!(
            next_spawn_log_filter(false, Some("seeddesk=debug,warn".into())),
            None
        );
    }

    #[test]
    fn supervisor_server_forwards_plain_and_filtered_restart_requests() {
        use std::os::unix::process::ExitStatusExt;

        let runtime = tempfile::tempdir().unwrap();
        let socket_path = runtime
            .path()
            .join(seeddesk::session_supervisor::SOCKET_NAME);
        let listener = seeddesk::session_supervisor::Listener::bind(runtime.path()).unwrap();
        let login = seeddesk::session_supervisor::Login {
            uid: unsafe { libc::geteuid() },
            id: "c3".into(),
            leader: 4243,
            vt: 9,
            greeter_seat: None,
        };
        let server = SupervisorServer::start(listener, login, 2).unwrap();

        // First: filtered restart over additive opcode 5 retains log_filter ephemerally.
        let broker1 = spawn_blocking_child();
        let pidfd1 = seeddesk_wait::Process::of_child(broker1.as_ref())
            .unwrap()
            .as_fd()
            .try_clone_to_owned()
            .unwrap();
        server.register_broker(41, broker1.as_ref().id(), pidfd1);
        server.mark_ready();
        let filter = "seeddesk=debug,warn";
        let mut filtered_frame = vec![5u8];
        filtered_frame.extend((filter.len() as u32).to_le_bytes());
        filtered_frame.extend(filter.as_bytes());
        assert_eq!(
            decode_restarting_reply(&query_supervisor_socket_bytes(
                &socket_path,
                &filtered_frame
            )),
            41
        );
        let state1 = decode_state_reply(&query_supervisor_socket(&socket_path, 1));
        assert_eq!(broker1.wait().signal(), Some(libc::SIGTERM));
        assert_eq!(
            server.clear_broker(),
            Some((state1.restart_nonce, Some(filter.to_owned())))
        );

        // Second: plain restart over legacy opcode 2 carries no log_filter override.
        let broker2 = spawn_blocking_child();
        let pidfd2 = seeddesk_wait::Process::of_child(broker2.as_ref())
            .unwrap()
            .as_fd()
            .try_clone_to_owned()
            .unwrap();
        server.register_broker(42, broker2.as_ref().id(), pidfd2);
        server.mark_ready();
        assert_eq!(
            decode_restarting_reply(&query_supervisor_socket(&socket_path, 2)),
            42
        );
        let state2 = decode_state_reply(&query_supervisor_socket(&socket_path, 1));
        assert_eq!(broker2.wait().signal(), Some(libc::SIGTERM));
        assert_eq!(server.clear_broker(), Some((state2.restart_nonce, None)));

        drop(server);
    }

    #[test]
    fn supervisor_socket_stays_responsive_during_blocked_recovery_and_refuses_restart() {
        use std::os::unix::process::ExitStatusExt;

        let runtime = tempfile::tempdir().unwrap();
        let socket_path = runtime
            .path()
            .join(seeddesk::session_supervisor::SOCKET_NAME);
        let listener = seeddesk::session_supervisor::Listener::bind(runtime.path()).unwrap();
        let login = seeddesk::session_supervisor::Login {
            uid: unsafe { libc::geteuid() },
            id: "c2".into(),
            leader: 4242,
            vt: 9,
            greeter_seat: None,
        };
        let mut server = SupervisorServer::start(listener, login, 2).unwrap();

        // Before the first broker starts (e.g. during Refresh::prepare):
        // status/login/contract answer immediately and Restart is refused.
        assert_eq!(
            decode_state_reply(&query_supervisor_socket(&socket_path, 1)),
            seeddesk::session_supervisor::BrokerState::default()
        );
        assert_eq!(
            decode_error_reply(&query_supervisor_socket(&socket_path, 2)),
            "the broker is not ready to restart"
        );
        assert_eq!(query_supervisor_socket(&socket_path, 3)[0], 0);
        assert_eq!(query_supervisor_socket(&socket_path, 4), [0, 2, 0, 0, 0]);

        // Register a live broker: Restart is refused while unready, accepted
        // once ready, records the restart nonce, wakes the main loop, signals
        // SIGTERM, and refuses a duplicate Restart.
        let broker = spawn_blocking_child();
        let broker_pid = broker.as_ref().id();
        let pidfd = seeddesk_wait::Process::of_child(broker.as_ref())
            .unwrap()
            .as_fd()
            .try_clone_to_owned()
            .unwrap();
        server.register_broker(77, broker_pid, pidfd);
        assert_eq!(
            decode_state_reply(&query_supervisor_socket(&socket_path, 1)),
            seeddesk::session_supervisor::BrokerState {
                token: 77,
                pid: broker_pid,
                ready: false,
                restart_pid: 0,
                restart_nonce: 0,
            }
        );
        assert_eq!(
            decode_error_reply(&query_supervisor_socket(&socket_path, 2)),
            "the broker is not ready to restart"
        );

        server.mark_ready();
        let original = decode_restarting_reply(&query_supervisor_socket(&socket_path, 2));
        assert_eq!(original, 77);
        assert!(seeddesk_wait::ready(
            server.restart_wake(),
            seeddesk_wait::Interest::Readable,
            &seeddesk_wait::Forever,
        )
        .unwrap());
        server.restart_wake().clear().unwrap();
        let restarting_state = decode_state_reply(&query_supervisor_socket(&socket_path, 1));
        assert_eq!(restarting_state.token, 77);
        assert_eq!(restarting_state.pid, broker_pid);
        assert!(restarting_state.ready);
        assert_eq!(restarting_state.restart_pid, broker_pid);
        assert_ne!(restarting_state.restart_nonce, 0);
        assert!(server.restart_next_look(WATCH.now()).is_some());
        assert_eq!(
            decode_error_reply(&query_supervisor_socket(&socket_path, 2)),
            "the broker is not ready to restart"
        );
        let status = broker.wait();
        assert_eq!(status.signal(), Some(libc::SIGTERM));
        assert_eq!(
            server.clear_broker(),
            Some((restarting_state.restart_nonce, None))
        );
        assert!(server.restart_next_look(WATCH.now()).is_none());

        // Block this supervisor thread completely (modeling synchronous
        // recover_programs + account_reports::collect + pacing pause + launch):
        // the client thread can only unblock us after every socket query
        // succeeds, proving the responder thread serves independently.
        let entered_recovery = Arc::new(seeddesk_wait::Wake::new().unwrap());
        let finish_recovery = Arc::new(seeddesk_wait::Wake::new().unwrap());
        let client_entered = Arc::clone(&entered_recovery);
        let client_finish = Arc::clone(&finish_recovery);
        let client_socket = socket_path.clone();
        let client_thread = std::thread::spawn(move || {
            assert!(seeddesk_wait::ready(
                &*client_entered,
                seeddesk_wait::Interest::Readable,
                &seeddesk_wait::Forever,
            )
            .unwrap());
            for _ in 0..4 {
                assert_eq!(
                    decode_state_reply(&query_supervisor_socket(&client_socket, 1)),
                    seeddesk::session_supervisor::BrokerState::default()
                );
                assert_eq!(
                    decode_error_reply(&query_supervisor_socket(&client_socket, 2)),
                    "the broker is not ready to restart"
                );
                assert_eq!(query_supervisor_socket(&client_socket, 3)[0], 0);
                assert_eq!(query_supervisor_socket(&client_socket, 4), [0, 2, 0, 0, 0]);
            }
            client_finish.wake().unwrap();
        });
        entered_recovery.wake().unwrap();
        assert!(seeddesk_wait::ready(
            &*finish_recovery,
            seeddesk_wait::Interest::Readable,
            &seeddesk_wait::Forever,
        )
        .unwrap());
        client_thread.join().unwrap();

        // Pausing for fexecve handoff preserves the bound socket path on disk,
        // and resuming after a failed exec continues serving queries.
        server.pause_for_handoff();
        assert!(socket_path.exists());
        server.resume_after_handoff();
        assert_eq!(query_supervisor_socket(&socket_path, 4), [0, 2, 0, 0, 0]);

        // Ending or already-exited brokers also refuse Restart cleanly.
        let mut ending = spawn_blocking_child();
        let ending_pidfd = seeddesk_wait::Process::of_child(ending.as_ref())
            .unwrap()
            .as_fd()
            .try_clone_to_owned()
            .unwrap();
        server.register_broker(88, ending.as_ref().id(), ending_pidfd);
        server.mark_ready();
        server.mark_ending();
        assert_eq!(
            decode_error_reply(&query_supervisor_socket(&socket_path, 2)),
            "the broker is not ready to restart"
        );
        drop(ending.as_mut().stdin.take());
        let _ = ending.wait();
        assert_eq!(server.clear_broker(), None);

        let mut exited = spawn_blocking_child();
        let exited_process = seeddesk_wait::Process::of_child(exited.as_ref()).unwrap();
        let exited_pidfd = exited_process.as_fd().try_clone_to_owned().unwrap();
        server.register_broker(99, exited.as_ref().id(), exited_pidfd);
        server.mark_ready();
        drop(exited.as_mut().stdin.take());
        assert!(exited_process.wait(&seeddesk_wait::Forever).unwrap());
        assert_eq!(
            decode_error_reply(&query_supervisor_socket(&socket_path, 2)),
            "the broker is not ready to restart"
        );
        let _ = exited.wait();
        assert_eq!(server.clear_broker(), None);

        // If a restarting broker ignores SIGTERM, check_restart_kill leaves it
        // alone before the 10-second deadline and sends SIGKILL once due.
        let mut stubborn = TestChild::new(
            Command::new("/bin/sh")
                .args(["-c", "trap '' TERM; printf r; exec /bin/cat"])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap(),
        );
        let mut ready_byte = [0u8; 1];
        std::io::Read::read_exact(stubborn.as_mut().stdout.as_mut().unwrap(), &mut ready_byte)
            .unwrap();
        assert_eq!(ready_byte, *b"r");
        let stubborn_pidfd = seeddesk_wait::Process::of_child(stubborn.as_ref())
            .unwrap()
            .as_fd()
            .try_clone_to_owned()
            .unwrap();
        server.register_broker(
            101,
            stubborn.as_ref().id(),
            stubborn_pidfd.try_clone().unwrap(),
        );
        server.mark_ready();
        assert_eq!(
            decode_restarting_reply(&query_supervisor_socket(&socket_path, 2)),
            101
        );
        let now = WATCH.now();
        server.check_restart_kill(now, &stubborn_pidfd).unwrap();
        assert!(stubborn.as_mut().try_wait().unwrap().is_none());
        assert!(server.restart_next_look(now).is_some());
        server
            .check_restart_kill(now + Duration::from_secs(11), &stubborn_pidfd)
            .unwrap();
        assert!(server.restart_next_look(now).is_none());
        let stubborn_status = stubborn.wait();
        assert_eq!(stubborn_status.signal(), Some(libc::SIGKILL));
        assert!(server.clear_broker().is_some());

        drop(server);
        assert!(!socket_path.exists());
    }

    #[test]
    fn cleanup_sigterm_grace_is_never_frozen_by_held_supervision_test_clock() {
        assert_ne!(CLEANUP_GRACE_WATCH, WATCH);
        let rules =
            seeddesk::clock::held::Rules::parse("hold account_broker.supervision\nhold login.*\n")
                .unwrap();
        assert_eq!(rules.held(WATCH.name()), Some(Duration::ZERO));
        assert_eq!(rules.held(CLEANUP_GRACE_WATCH.name()), None);
    }
}

#[cfg(all(test, not(feature = "fault-injection")))]
mod production_fixture_settings_tests {
    use super::*;
    #[test]
    fn production_account_launch_ignores_fault_settings() {
        let home = tempfile::tempdir().unwrap();
        let layout =
            RuntimeLocations::for_account(unsafe { libc::geteuid() }, home.path()).unwrap();
        std::fs::create_dir_all(layout.resolve(locations::PRIVATE_ROOT)).unwrap();
        seeddesk_atomic_file::write(
            layout
                .resolve(locations::PRIVATE_ROOT)
                .join("vm-launch-settings.json"),
            b"malformed",
        )
        .unwrap();
        let mut command = Command::new("fixture-unused-executable");
        apply_fault_launch_settings(&mut command, &layout).unwrap();
        assert!(command.get_envs().next().is_none());
    }
}

#[cfg(all(test, feature = "fault-injection"))]
mod fault_fixture_settings_tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn settings(home: &Path, bytes: &[u8]) -> RuntimeLocations {
        let layout = RuntimeLocations::for_account(unsafe { libc::geteuid() }, home).unwrap();
        let root = layout.resolve(locations::PRIVATE_ROOT);
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("vm-launch-settings.json");
        seeddesk_atomic_file::write(&path, bytes).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        layout
    }

    #[test]
    fn account_fault_holder_reads_only_the_bounded_strict_fixture_shape() {
        let home = tempfile::tempdir().unwrap();
        let layout = settings(
            home.path(),
            br#"{"fault":"vt-switch-noop","power_bus":"/var/tmp/seeddesk-power-fixture-test/bus"}"#,
        );
        let mut command = Command::new("fixture-unused-executable");
        apply_fault_launch_settings(&mut command, &layout).unwrap();
        let values: std::collections::BTreeMap<_, _> = command
            .get_envs()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().into_owned(),
                    value.unwrap().to_string_lossy().into_owned(),
                )
            })
            .collect();
        assert_eq!(values.len(), 2);
        assert_eq!(values["SEEDDESK_FAULT"], "vt-switch-noop");
        assert_eq!(
            values["SEEDDESK_TEST_POWER_BUS"],
            "/var/tmp/seeddesk-power-fixture-test/bus"
        );
        for bytes in [
            br#"{"unknown":1}"#.as_slice(),
            br#"{"fault":"../other"}"#,
            br#"{"power_bus":"/tmp/other/bus"}"#,
            br#"{"snapshot_seconds":0}"#,
            br#"{"snapshot_seconds":61}"#,
            br#"{"fault":"a","fault":"b"}"#,
        ] {
            let layout = settings(home.path(), bytes);
            assert!(apply_fault_launch_settings(
                &mut Command::new("fixture-unused-executable"),
                &layout
            )
            .is_err());
        }
        let layout = settings(home.path(), &[b' '; 4097]);
        assert!(apply_fault_launch_settings(&mut command, &layout).is_err());
        let layout = settings(home.path(), b"{}");
        let path = layout
            .resolve(locations::PRIVATE_ROOT)
            .join("vm-launch-settings.json");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(apply_fault_launch_settings(&mut command, &layout).is_err());
        std::fs::remove_file(&path).unwrap();
        symlink(home.path().join("absent"), &path).unwrap();
        assert!(apply_fault_launch_settings(&mut command, &layout).is_err());
    }
}

pub(crate) fn greeter_seat_in(environment: &[u8]) -> Option<String> {
    environment
        .split(|byte| *byte == 0)
        .filter_map(|assignment| std::str::from_utf8(assignment).ok())
        .find_map(|assignment| assignment.strip_prefix("XDG_SEAT_PATH")?.strip_prefix('='))
        .filter(|seat| seeddesk::login_session::valid_display_manager_seat(seat))
        .map(str::to_owned)
}

#[cfg(test)]
mod greeter_tests {
    use super::greeter_seat_in;
    #[test]
    fn the_greeter_is_where_the_display_manager_said_it_is() {
        assert_eq!(
            greeter_seat_in(
                b"HOME=/home/a\0XDG_SEAT_PATH=/org/freedesktop/DisplayManager/Seat0\0LANG=C"
            ),
            Some("/org/freedesktop/DisplayManager/Seat0".to_owned())
        );
        for environment in [
            b"HOME=/home/a\0LANG=C".as_slice(),
            b"XDG_SEAT_PATH=/somewhere/else\0",
            b"XDG_SEAT_PATHS=/org/freedesktop/DisplayManager/Seat0\0",
        ] {
            assert_eq!(greeter_seat_in(environment), None);
        }
    }
}
