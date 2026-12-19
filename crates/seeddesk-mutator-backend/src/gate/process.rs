//! Supervised children, process-tree termination, reaping, and output pumping.

use crate::gate::output_log::{GateLogStream, GateOutputLog};
use crate::gate::protocol::{
    write_build_frame, BUILD_BROKER_CANCEL_DRAIN_MAX_BYTES, BUILD_BROKER_IO_CHUNK_BYTES,
    BUILD_FRAME_STDERR,
};
use crate::set_nonblocking;
use anyhow::{Context, Result};
use seeddesk_core::lock_diagnostics::{ChildShare, HeldFlock};
use seeddesk_core::spawner::{ChildCommand, Prepared, Program, Slot};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    ffi::OsStr,
    fs::{self},
    io::{self, Read},
    os::{
        fd::{AsFd, AsRawFd, RawFd},
        unix::{net::UnixStream, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex, MutexGuard, OnceLock, TryLockError,
    },
    thread,
    time::Duration,
};

/// Waits until `child` exits, or `bound` passes, without reaping it: whether
/// it exited. The zombie keeps pinning its PID until the caller reaps it, so
/// its process group can still be signalled without racing PID reuse.
pub fn await_child_exit_without_reaping(
    child: &Child,
    bound: &impl seeddesk_wait::Bound,
) -> io::Result<bool> {
    seeddesk_wait::Process::of_child(child)?.wait(bound)
}

pub fn await_connection_or_stop(
    listener: &impl std::os::fd::AsFd,
    stop: &seeddesk_wait::Flag,
) -> io::Result<()> {
    seeddesk_wait::first_ready(
        &[
            (listener.as_fd(), seeddesk_wait::Interest::Readable),
            (stop.as_fd(), seeddesk_wait::Interest::Readable),
        ],
        &seeddesk_wait::Forever,
    )
    .map(|_| ())
}

/// Observes child exit without reaping so the zombie pins the PID, closing the PID-reuse race
/// between waitpid and kill(-pid, ...).
pub fn child_exit_observed_without_reaping(child: &Child) -> io::Result<bool> {
    child_terminal_observed_without_reaping(child).map(|status| status.is_some())
}

pub fn child_terminal_observed_without_reaping(
    child: &Child,
) -> io::Result<Option<serde_json::Value>> {
    let id = libc::id_t::try_from(child.id())
        .map_err(|_| io::Error::other("child PID does not fit waitid's identifier type"))?;
    loop {
        let mut information = unsafe { std::mem::zeroed::<libc::siginfo_t>() };
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                id,
                &mut information,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if result == 0 {
            if unsafe { information.si_pid() } == 0 {
                return Ok(None);
            }
            let code = information.si_code;
            if !matches!(code, libc::CLD_EXITED | libc::CLD_KILLED | libc::CLD_DUMPED) {
                return Err(io::Error::other(
                    "waitid returned a nonterminal child state",
                ));
            }
            return Ok(Some(
                serde_json::json!({"kind":if code == libc::CLD_EXITED { "exit" } else { "signal" },
                "value":unsafe { information.si_status() },"core_dumped":code == libc::CLD_DUMPED}),
            ));
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

pub fn wait_observed_child(child: &mut Child) -> io::Result<std::process::ExitStatus> {
    let pid = libc::pid_t::try_from(child.id())
        .map_err(|_| io::Error::other("child PID does not fit pid_t"))?;
    loop {
        match child.wait() {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => {
                if result.is_ok()
                    || result
                        .as_ref()
                        .is_err_and(|error| error.raw_os_error() == Some(libc::ECHILD))
                {
                    forget_supervised_sandbox_child(pid);
                }
                return result;
            }
        }
    }
}

pub fn try_wait_observed_child(child: &mut Child) -> io::Result<Option<std::process::ExitStatus>> {
    let pid = libc::pid_t::try_from(child.id())
        .map_err(|_| io::Error::other("child PID does not fit pid_t"))?;
    let result = child.try_wait();
    if matches!(result, Ok(Some(_)))
        || result
            .as_ref()
            .is_err_and(|error| error.raw_os_error() == Some(libc::ECHILD))
    {
        forget_supervised_sandbox_child(pid);
    }
    result
}

/// Kills the process group led by a child spawned with process_group(0) (PID == PGID). Never call
/// on a child without its own group, or the negated PID signals this process's own group.
pub fn kill_process_group(child: &Child) {
    let Ok(process_group) = i32::try_from(child.id()) else {
        return;
    };
    unsafe {
        libc::kill(-process_group, libc::SIGKILL);
    }
}

/// Tracks killed child PIDs and their leased lock shares until one nonblocking waitpid reaps each,
/// dropping shares immediately upon reap. running is retryable (not OnceLock) so thread-spawn
/// failure under pressure does not permanently disable reaping.
#[derive(Debug, Default)]
pub struct TerminatedChildReaper {
    pub pending: Mutex<BTreeMap<libc::pid_t, Vec<ChildShare>>>,
    administration: Mutex<BTreeMap<libc::pid_t, HeldFlock>>,
    pub running: AtomicBool,
    pub queued: seeddesk_wait::Signal,
    /// Notified whenever a PID leaves `pending`, reaped, and whenever the
    /// worker stops.
    pub reaped: seeddesk_wait::Signal,
}

pub const MAX_CHILD_REAPS_PER_FRONTEND_POLL: usize = 64;
pub const MAX_CHILD_REAPS_PER_WORKER_POLL: usize = 256;
pub const MAX_ADOPTED_CHILD_REAPS_PER_HOST_POLL: usize = 256;

/// Registry of direct sandbox Child PIDs in this subreaper process. Separating them from adopted
/// Bubblewrap monitors or nested namespace inits lets the adopted-child reaper consume orphans
/// without stealing exit statuses from active Child waiters.
pub fn supervised_sandbox_children() -> &'static Mutex<BTreeSet<libc::pid_t>> {
    static CHILDREN: OnceLock<Mutex<BTreeSet<libc::pid_t>>> = OnceLock::new();
    CHILDREN.get_or_init(|| Mutex::new(BTreeSet::new()))
}

/// In-flight spawn reservation count preventing the adopted-child reaper from consuming a child
/// between fork/exec and registration without holding the registry mutex across spawn. Relaxed
/// ordering suffices because all updates and the reaper's zero check hold that mutex.
static SANDBOX_SPAWNS_PENDING: AtomicUsize = AtomicUsize::new(0);

struct SandboxSpawnRegistration {
    pid: Option<libc::pid_t>,
}

impl SandboxSpawnRegistration {
    fn begin() -> io::Result<Self> {
        let _registry = supervised_sandbox_children()
            .lock()
            .map_err(|_| io::Error::other("supervised sandbox child registry was poisoned"))?;
        SANDBOX_SPAWNS_PENDING.fetch_add(1, Ordering::Relaxed);
        Ok(Self { pid: None })
    }
}

impl Drop for SandboxSpawnRegistration {
    fn drop(&mut self) {
        let mut registry = supervised_sandbox_children()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(pid) = self.pid {
            registry.insert(pid);
        }
        SANDBOX_SPAWNS_PENDING.fetch_sub(1, Ordering::Relaxed);
        drop(registry);
        crate::events::notify();
    }
}

/// Spawns and registers a sandbox fenced against parent death before exec, avoiding the post-exec
/// window in setpriv/bwrap. Uses a fork+pre_exec hook (binding Linux PDEATHSIG to the spawning
/// thread, which must outlive the child) and incurs COW faults; use ParentFencedCommand
/// (posix_spawn) for frequent spawns like Git reads.
pub fn spawn_supervised_sandbox_child(command: &mut Command) -> io::Result<Child> {
    fence_against_parent_death(command);
    spawn_registered_sandbox_child(command)
}

/// The hook [`spawn_supervised_sandbox_child`] gives a child: the
/// parent-death signal, armed before its first `exec`, and the check that the
/// process that spawned it is still its parent.
fn fence_against_parent_death(command: &mut Command) {
    let parent = unsafe { libc::getpid() };
    // SAFETY: this hook uses only async-signal-safe syscalls and OS errors.
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::getppid() != parent {
                return Err(io::Error::from_raw_os_error(libc::ECHILD));
            }
            Ok(())
        });
    }
}

pub const PARENT_FENCE_SETPRIV: &str = "/usr/bin/setpriv";
pub const PARENT_FENCE_SHELL: &str = "/bin/sh";

/// Runs after setpriv arms PDEATHSIG in the same process: if the parent died earlier, adoption
/// already changed $PPID (and the live adopter could not reuse the parent's PID), so checking $PPID
/// == $1 closes the pre-arm race.
const PARENT_FENCE: &str = "[ \"$PPID\" = \"$1\" ] || exit 1; shift; exec \"$@\"";

/// Self-fencing sandbox command using posix_spawn (avoiding fork COW) via setpriv --pdeathsig KILL
/// and PARENT_FENCE in one process, keeping PDEATHSIG bound to the spawning thread. Must be
/// constructed in the spawning process because it embeds that process's PID.
#[derive(Debug)]
pub struct ParentFencedCommand {
    command: Command,
}

impl ParentFencedCommand {
    /// `setpriv` starts [`PARENT_FENCE_SETPRIV`], directly or through programs that only `exec` it.
    /// Anything that changes the process's security label belongs there rather than after the
    /// fence: the kernel may clear an armed parent-death signal when the label changes.
    pub fn new(
        setpriv: Command,
        setpriv_options: &[&str],
        program: impl AsRef<std::ffi::OsStr>,
    ) -> Self {
        let mut command = setpriv;
        command
            .args(["--pdeathsig", "KILL"])
            .args(setpriv_options)
            .args([
                "--",
                PARENT_FENCE_SHELL,
                "-c",
                PARENT_FENCE,
                "seeddesk-parent-fence",
            ])
            .arg(std::process::id().to_string())
            .arg(program);
        Self { command }
    }
}

impl std::ops::Deref for ParentFencedCommand {
    type Target = Command;

    fn deref(&self) -> &Command {
        &self.command
    }
}

impl std::ops::DerefMut for ParentFencedCommand {
    fn deref_mut(&mut self) -> &mut Command {
        &mut self.command
    }
}

/// Spawn and register a command that carries its own parent fence. Nothing
/// is added to it, so it is spawned without a fork unless the caller gave it
/// a hook of its own.
pub fn spawn_parent_fenced_sandbox_child(command: &mut ParentFencedCommand) -> io::Result<Child> {
    spawn_registered_sandbox_child(&mut command.command)
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub static SANDBOX_SPAWNS_ON_THIS_THREAD: std::cell::Cell<u64> =
        const { std::cell::Cell::new(0) };
}

/// Reserves a spawn before launch and registers its PID on success (or drops the reservation on
/// error/unwind) so the adopted-child reaper skips without waiting for exec.
fn spawn_registered_sandbox_child(command: &mut Command) -> io::Result<Child> {
    register_sandbox_spawn(|| command.spawn())
}

pub fn register_sandbox_spawn(spawn: impl FnOnce() -> io::Result<Child>) -> io::Result<Child> {
    let mut registration = SandboxSpawnRegistration::begin()?;
    let mut child = spawn()?;
    #[cfg(any(test, feature = "test-support"))]
    SANDBOX_SPAWNS_ON_THIS_THREAD.set(SANDBOX_SPAWNS_ON_THIS_THREAD.get() + 1);
    let pid = match libc::pid_t::try_from(child.id()) {
        Ok(pid) => pid,
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::other("sandbox child PID does not fit pid_t"));
        }
    };
    registration.pid = Some(pid);
    Ok(child)
}

pub fn forget_supervised_sandbox_child(pid: libc::pid_t) {
    if let Ok(mut supervised) = supervised_sandbox_children().lock() {
        supervised.remove(&pid);
    }
}

/// Runs a sandbox like Command::output while registered as a supervised child; plain
/// Command::output leaves Bubblewrap unknown to the chat host's adopted-child reaper, which can
/// steal the zombie and cause ECHILD.
#[cfg(any(test, feature = "test-support"))]
pub fn supervised_sandbox_output(command: &mut Command) -> io::Result<Output> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = spawn_supervised_sandbox_child(command)?;
    let pid = libc::pid_t::try_from(child.id())
        .map_err(|_| io::Error::other("child PID does not fit pid_t"))?;
    let output = child.wait_with_output();
    forget_supervised_sandbox_child(pid);
    output
}

/// Builds a spawner ChildCommand preserving std::process::Command defaults (current process env and
/// working directory when unset on command), which the spawner otherwise omits.
pub fn inheriting_launch(command: &Command) -> ChildCommand<'static> {
    let mut launch = ChildCommand::new(Program::path(command.get_program()));
    launch.args(command.get_args()).envs(std::env::vars_os());
    for (name, value) in command.get_envs() {
        match value {
            Some(value) => {
                launch.env(name, value);
            }
            None => {
                launch.env_remove(name);
            }
        }
    }
    launch.current_dir(directory_of(command));
    launch
}

/// The directory `command` starts its program in. `.` is the directory the
/// child was forked in, so entering it changes nothing, exactly as a standard
/// spawn that names no directory changes nothing.
fn directory_of(command: &Command) -> &Path {
    command.get_current_dir().unwrap_or(Path::new("."))
}

/// Records sandbox FD binds by arg-list index to splice at spawner launch (since Command cannot
/// carry FDs) along with destination/identity pairs for check_held_places; SlotDescriptors pairs
/// borrowed FDs with target slots.
#[cfg(any(test, feature = "test-support"))]
pub type SlotDescriptors<'a> = Vec<(std::os::fd::BorrowedFd<'a>, Slot)>;

#[derive(Debug, Default)]
pub struct DescriptorBinds {
    records: Vec<DescriptorBind>,
    mounts: Vec<crate::BrokerMount>,
    /// When `$HOME` resolves through a symlink (`named` -> `resolved`), both
    /// spellings name the same path inside the sandbox; normalizing one to the
    /// other lets [`Self::places`] recognize when a later bind covers earlier
    /// places written under the other spelling.
    path_alias: Option<(PathBuf, PathBuf)>,
}

#[derive(Debug)]
struct DescriptorBind {
    index: usize,
    arguments: Vec<seeddesk_core::spawner::ChildValue>,
    place: Option<(PathBuf, seeddesk_tool_sandbox::Identity)>,
}

impl DescriptorBinds {
    /// Bind the folder or file `descriptor` points at to `destination`,
    /// where the builder's argument list ends now.
    pub fn bind(
        &mut self,
        command: &Command,
        descriptor: std::os::fd::BorrowedFd<'_>,
        destination: &Path,
        writable: bool,
    ) -> io::Result<()> {
        let identity = seeddesk_tool_sandbox::Identity::of_descriptor(descriptor)?;
        self.records.push(DescriptorBind {
            index: command.get_args().count(),
            arguments: vec![
                seeddesk_core::spawner::ChildValue::from(if writable {
                    "--bind-fd"
                } else {
                    "--ro-bind-fd"
                }),
                seeddesk_core::spawner::ChildValue::opened_number(descriptor)?,
                seeddesk_core::spawner::ChildValue::from(destination),
            ],
            place: Some((destination.to_path_buf(), identity)),
        });
        Ok(())
    }

    /// The place of a bind the builder wrote itself, from `descriptor`
    /// handed over at a slot, at the end of its argument list now.
    pub fn slot_place(
        &mut self,
        command: &Command,
        descriptor: RawFd,
        destination: &Path,
    ) -> io::Result<()> {
        // SAFETY: the caller keeps the descriptor open until the sandbox is
        // spawned, as every descriptor handed over at a slot is kept.
        let descriptor = unsafe { std::os::fd::BorrowedFd::borrow_raw(descriptor) };
        self.records.push(DescriptorBind {
            index: command.get_args().count(),
            arguments: Vec::new(),
            place: Some((
                destination.to_path_buf(),
                seeddesk_tool_sandbox::Identity::of_descriptor(descriptor)?,
            )),
        });
        Ok(())
    }

    /// The place of a file or folder the chat-sandbox assembly mounts before
    /// Bubblewrap runs, which holds the object of `identity`, at the end of
    /// the builder's argument list now.
    pub fn assembled_place(
        &mut self,
        command: &Command,
        destination: &Path,
        identity: seeddesk_tool_sandbox::Identity,
    ) {
        self.records.push(DescriptorBind {
            index: command.get_args().count(),
            arguments: Vec::new(),
            place: Some((destination.to_path_buf(), identity)),
        });
    }

    /// The chat-sandbox assembly's own arguments, spliced in at `index` of
    /// the builder's argument list: they are known only once the sandbox is
    /// built, and stand before Bubblewrap's.
    pub fn assembly_arguments(
        &mut self,
        index: usize,
        arguments: Vec<seeddesk_core::spawner::ChildValue>,
    ) {
        self.records.push(DescriptorBind {
            index,
            arguments,
            place: None,
        });
    }

    pub fn broker_mounts(
        &mut self,
        index: usize,
        shared: &Path,
        mounts: &[crate::BrokerMount],
    ) -> io::Result<()> {
        for mount in mounts {
            self.records.push(DescriptorBind {
                index,
                arguments: mount.arguments(shared)?,
                place: Some(mount.place()?),
            });
            self.mounts.push(mount.clone());
        }
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Record that `from` and `to` name the same directory inside the sandbox
    /// (for example a symlinked `$HOME` and its resolved target), so
    /// [`Self::places`] recognizes covering across both spellings.
    pub fn set_path_alias(&mut self, from: PathBuf, to: PathBuf) {
        if from != to {
            self.path_alias = Some((from, to));
        }
    }

    /// Every place the check inside the sandbox compares, in the order the
    /// binds stand in the final argument list. A later bind covers every
    /// earlier place at or below its destination, so only the covering bind
    /// and places mounted after it stay in the check.
    pub fn places(&self) -> Vec<(PathBuf, seeddesk_tool_sandbox::Identity)> {
        fn normalize<'a>(
            path: &'a Path,
            alias: Option<&(PathBuf, PathBuf)>,
        ) -> std::borrow::Cow<'a, Path> {
            if let Some((from, to)) = alias {
                if let Ok(rest) = path.strip_prefix(from) {
                    return std::borrow::Cow::Owned(to.join(rest));
                }
            }
            std::borrow::Cow::Borrowed(path)
        }
        let mut places: Vec<(PathBuf, seeddesk_tool_sandbox::Identity)> = Vec::new();
        for record in self.ordered() {
            if let Some((destination, identity)) = &record.place {
                let covered = normalize(destination, self.path_alias.as_ref());
                places.retain(|(earlier, _)| {
                    !normalize(earlier, self.path_alias.as_ref()).starts_with(covered.as_ref())
                });
                places.push((destination.clone(), *identity));
            }
        }
        places
    }

    /// The records in the order they stand in the final argument list:
    /// by index, and in recording order at one index.
    fn ordered(&self) -> Vec<&DescriptorBind> {
        let mut ordered = self.records.iter().collect::<Vec<_>>();
        ordered.sort_by_key(|record| record.index);
        ordered
    }

    /// Splice every recorded bind into `arguments`, the builder's list,
    /// each through `insert` at the index it was recorded at. Inserting from
    /// the last place to the first leaves every earlier index where it was.
    pub fn splice<E>(
        &self,
        mut insert: impl FnMut(usize, Vec<seeddesk_core::spawner::ChildValue>) -> Result<(), E>,
    ) -> Result<(), E> {
        for record in self.ordered().into_iter().rev() {
            if !record.arguments.is_empty() {
                insert(record.index, record.arguments.clone())?;
            }
        }
        Ok(())
    }

    pub fn spliced_arguments(&self, command: &Command) -> Vec<std::ffi::OsString> {
        let mut arguments = command
            .get_args()
            .map(OsStr::to_os_string)
            .collect::<Vec<_>>();
        let _ = self.splice::<std::convert::Infallible>(|index, values| {
            let index = index.min(arguments.len());
            arguments.splice(
                index..index,
                values
                    .iter()
                    .map(seeddesk_core::spawner::ChildValue::render),
            );
            Ok(())
        });
        arguments
    }
}

/// Builds a Bubblewrap command handing over FDs at explicit slots rather than parent FD numbers.
/// Uses plain Command when no FDs are handed over, else the spawner—requiring streams, process
/// group, cleared env, and priority to be tracked here (so no &mut Command access); callers must
/// keep FDs open until spawn.
#[derive(Debug)]
pub struct SandboxCommand {
    command: Command,
    environment_cleared: bool,
    background_priority: bool,
    inherited: Vec<(RawFd, Slot)>,
    held: Vec<RawFd>,
    stdin: Option<Stdio>,
    stdout: Option<Stdio>,
    stderr: Option<Stdio>,
    process_group: Option<libc::pid_t>,
    binds: DescriptorBinds,
    quarantine_stderr: Option<PathBuf>,
    /// The sealed files the sandbox receives as its provider files and kernel
    /// wall, kept open until it is spawned.
    provider_inputs: Vec<std::fs::File>,
}

impl From<Command> for SandboxCommand {
    /// Wraps command handing over nothing yet; spawner launches drop Command-level env_clear() or
    /// hooks unless recorded via SandboxCommand methods.
    fn from(command: Command) -> Self {
        Self {
            command,
            environment_cleared: false,
            background_priority: false,
            inherited: Vec::new(),
            held: Vec::new(),
            stdin: None,
            stdout: None,
            stderr: None,
            process_group: None,
            binds: DescriptorBinds::default(),
            quarantine_stderr: None,
            provider_inputs: Vec::new(),
        }
    }
}

impl std::ops::Deref for SandboxCommand {
    type Target = Command;

    fn deref(&self) -> &Command {
        &self.command
    }
}

impl SandboxCommand {
    #[cfg(any(test, feature = "test-support"))]
    pub fn directory_mount_binding(
        &self,
        source: &Path,
        destination: &Path,
    ) -> io::Result<Option<(u64, u64)>> {
        for mount in &self.binds.mounts {
            if let Some(binding) = mount.directory_binding(source, destination)? {
                return Ok(Some(binding));
            }
        }
        Ok(None)
    }

    pub fn with_binds(command: Command, binds: DescriptorBinds) -> Self {
        let mut sandbox = Self::from(command);
        sandbox.binds = binds;
        sandbox
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn prepared_arguments(&self) -> Vec<std::ffi::OsString> {
        self.binds.spliced_arguments(&self.command)
    }

    /// Mark a Quarantine provider's sandbox: what its program writes to
    /// standard error is kept only in `path`, a file in the chat store that
    /// no chat sees, never in the component log.
    pub fn quarantine_stderr(&mut self, path: PathBuf) -> &mut Self {
        self.quarantine_stderr = Some(path);
        self
    }

    pub fn quarantine_stderr_path(&self) -> Option<&Path> {
        self.quarantine_stderr.as_deref()
    }

    pub fn environment_cleared(&mut self) -> &mut Self {
        self.environment_cleared = true;
        self
    }

    /// The builder lowered the command's priority with
    /// [`seeddesk_core::gate_priority::configure_background_work_priority`],
    /// whose hook a launch through the spawner installs again.
    pub fn background_priority(&mut self) -> &mut Self {
        self.background_priority = true;
        self
    }

    pub fn inherit(&mut self, descriptor: RawFd, slot: Slot) -> &mut Self {
        self.inherited.push((descriptor, slot));
        self
    }

    pub(crate) fn provider_inputs(&mut self, files: Vec<std::fs::File>) -> &mut Self {
        self.provider_inputs = files;
        self
    }

    /// Let the sandbox hold `descriptor`, a lease it is never told about,
    /// unless it already receives that descriptor at a slot.
    pub fn hold(&mut self, descriptor: RawFd) -> &mut Self {
        if !self
            .inherited
            .iter()
            .any(|(inherited, _)| *inherited == descriptor)
        {
            self.held.push(descriptor);
        }
        self
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn inherited(&self) -> Vec<(std::os::fd::BorrowedFd<'_>, Slot)> {
        self.inherited
            .iter()
            .map(|&(descriptor, slot)| {
                // SAFETY: open until the sandbox is spawned, as above.
                (
                    unsafe { std::os::fd::BorrowedFd::borrow_raw(descriptor) },
                    slot,
                )
            })
            .collect()
    }

    /// Returns launch arguments and slot-mapped descriptors (including builder-opened binds
    /// assigned to a slot range unused by chat sandboxes) for alternative test launchers.
    #[cfg(any(test, feature = "test-support"))]
    pub fn arguments_at_slots(&self) -> io::Result<(Vec<std::ffi::OsString>, SlotDescriptors<'_>)> {
        let mut arguments = self.prepared_arguments();
        let mut descriptors = self.inherited();
        let slot_numbers = descriptors
            .iter()
            .map(|(_, slot)| slot.number().to_string())
            .collect::<Vec<_>>();
        let mut handed = 0;
        for index in 1..arguments.len() {
            let named = arguments[index].to_str().unwrap_or_default().to_owned();
            if !matches!(
                arguments[index - 1].to_str(),
                Some("--bind-fd" | "--ro-bind-fd")
            ) || slot_numbers.contains(&named)
            {
                continue;
            }
            let descriptor: RawFd = named
                .parse()
                .map_err(|_| io::Error::other("a descriptor bind names no descriptor"))?;
            let slot = seeddesk_core::spawner::SlotRange::RECORDING_FILES.slot(handed)?;
            handed += 1;
            // SAFETY: the recorder keeps this copy open as long as `self`.
            descriptors.push((
                unsafe { std::os::fd::BorrowedFd::borrow_raw(descriptor) },
                slot,
            ));
            arguments[index] = slot.number().to_string().into();
        }
        Ok((arguments, descriptors))
    }

    pub fn env(&mut self, name: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> &mut Self {
        self.command.env(name, value);
        self
    }

    pub fn envs(
        &mut self,
        variables: impl IntoIterator<Item = (impl AsRef<OsStr>, impl AsRef<OsStr>)>,
    ) -> &mut Self {
        self.command.envs(variables);
        self
    }

    pub fn env_remove(&mut self, name: impl AsRef<OsStr>) -> &mut Self {
        self.command.env_remove(name);
        self
    }

    pub fn stdin(&mut self, stdin: impl Into<Stdio>) -> &mut Self {
        self.stdin = Some(stdin.into());
        self
    }

    pub fn stdout(&mut self, stdout: impl Into<Stdio>) -> &mut Self {
        self.stdout = Some(stdout.into());
        self
    }

    pub fn stderr(&mut self, stderr: impl Into<Stdio>) -> &mut Self {
        self.stderr = Some(stderr.into());
        self
    }

    pub fn process_group(&mut self, group: libc::pid_t) -> &mut Self {
        self.process_group = Some(group);
        self
    }

    /// Spawn the sandbox as [`Command::spawn`] does: not registered, and
    /// not fenced against this process's death beyond Bubblewrap's own.
    #[cfg(any(test, feature = "test-support"))]
    pub fn spawn(&mut self) -> io::Result<Child> {
        self.start(|starting| starting.spawn())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn output(&mut self) -> io::Result<Output> {
        self.start(|starting| starting.output())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn status(&mut self) -> io::Result<std::process::ExitStatus> {
        self.spawn()?.wait()
    }

    pub fn spawn_supervised(&mut self) -> io::Result<Child> {
        self.start(|mut starting| {
            fence_against_parent_death(starting.command());
            register_sandbox_spawn(|| starting.spawn())
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn supervised_output(&mut self) -> io::Result<Output> {
        self.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = self.spawn_supervised()?;
        let pid = libc::pid_t::try_from(child.id())
            .map_err(|_| io::Error::other("child PID does not fit pid_t"))?;
        let output = child.wait_with_output();
        forget_supervised_sandbox_child(pid);
        output
    }

    /// Concurrently drains cleanup stdout/stderr to bounded tails (marking omitted bytes).
    /// Subscribes to attention before checking cancelled to avoid missed wakeups; runs even after
    /// an already-cancelled build (stopping only on new cancellation) and kills the process group
    /// before reaping the pinned leader.
    pub fn supervised_cleanup_output(
        &mut self,
        stop: &seeddesk_wait::Flag,
        attention: &seeddesk_wait::Wake,
        cancelled: impl Fn() -> bool,
    ) -> io::Result<Output> {
        let was_stopped = stop.is_raised();
        let was_cancelled = cancelled();
        self.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        let mut child = self.spawn_supervised()?;
        let output = capture_cleanup_output(
            &mut child,
            (!was_stopped).then_some(stop),
            attention,
            || !was_cancelled && cancelled(),
        );
        if output.is_err() {
            // Includes pipe setup/read/wait failures and cancellation. Keep
            // the registry entry until the ordinary reaper consumes the PID.
            terminate_process_tree(&mut child);
        }
        output
    }

    fn start<T>(
        &mut self,
        start: impl FnOnce(StartingSandbox<'_>) -> io::Result<T>,
    ) -> io::Result<T> {
        self.start_in_group(None, start)
    }

    fn start_in_group<T>(
        &mut self,
        group: Option<(std::os::fd::BorrowedFd<'_>, &Path)>,
        start: impl FnOnce(StartingSandbox<'_>) -> io::Result<T>,
    ) -> io::Result<T> {
        for mount in &self.binds.mounts {
            mount.validate()?;
        }
        let streams = [self.stdin.take(), self.stdout.take(), self.stderr.take()];
        if self.inherited.is_empty() && group.is_none() && self.binds.is_empty() {
            crate::inherit_file_descriptors(&mut self.command, &self.held);
            configure_streams(&mut self.command, streams, self.process_group);
            return start(StartingSandbox::Built(&mut self.command));
        }
        let mut launch = if self.environment_cleared {
            let mut launch = ChildCommand::from_command(&self.command);
            launch.current_dir(directory_of(&self.command));
            launch
        } else {
            inheriting_launch(&self.command)
        };
        self.binds
            .splice(|index, values| launch.insert_args(index, values).map(|_| ()))?;
        for &(descriptor, slot) in &self.inherited {
            // SAFETY: open until the sandbox is spawned, as above.
            launch.inherit(
                unsafe { std::os::fd::BorrowedFd::borrow_raw(descriptor) },
                slot,
            );
        }
        for &descriptor in &self.held {
            // SAFETY: open until the sandbox is spawned, as above.
            launch.keep(unsafe { std::os::fd::BorrowedFd::borrow_raw(descriptor) });
        }
        let mut prepared = match group {
            Some((procs, path)) => launch.prepare_in_group(procs, path)?,
            None => launch.prepare()?,
        };
        configure_streams(prepared.command(), streams, self.process_group);
        if self.background_priority {
            // Also sets the environment that names it again, to the values
            // the builder already carries.
            seeddesk_core::gate_priority::configure_background_work_priority(prepared.command())
                .map_err(|error| {
                    io::Error::new(
                        error.kind(),
                        format!("set the Mutator worker's background priority: {error}"),
                    )
                })?;
        }
        start(StartingSandbox::Prepared(Box::new(prepared)))
    }
}

/// A cleanup's diagnostics, not a limit on the program or the chat. Readers
/// keep draining after this many bytes, discarding only earlier log text.
pub const CLEANUP_OUTPUT_TAIL_BYTES: usize = 64 * 1024;

#[derive(Default)]
struct CleanupOutputTail {
    bytes: VecDeque<u8>,
    omitted: u64,
    incomplete: bool,
}

impl CleanupOutputTail {
    fn retain(&mut self, bytes: &[u8]) {
        let kept = bytes.len().min(CLEANUP_OUTPUT_TAIL_BYTES);
        let removed = self
            .bytes
            .len()
            .saturating_sub(CLEANUP_OUTPUT_TAIL_BYTES - kept);
        self.bytes.drain(..removed);
        self.omitted = self
            .omitted
            .saturating_add((removed + bytes.len() - kept) as u64);
        self.bytes.extend(&bytes[bytes.len() - kept..]);
    }

    /// A bounded nonblocking turn for one stream. The other pipe and the
    /// cancellation get a turn even while this writer keeps producing.
    fn drain(&mut self, reader: &mut (impl Read + ?Sized), chunks: usize) -> io::Result<bool> {
        let mut buffer = [0; BUILD_BROKER_IO_CHUNK_BYTES];
        for _ in 0..chunks {
            match reader.read(&mut buffer) {
                Ok(0) => return Ok(true),
                Ok(count) => self.retain(&buffer[..count]),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                Err(error) => return Err(error),
            }
        }
        Ok(false)
    }

    fn finish(self) -> Vec<u8> {
        let mut output = if self.omitted == 0 {
            Vec::new()
        } else {
            format!("[cleanup output omitted {} earlier bytes]\n", self.omitted).into_bytes()
        };
        output.extend(self.bytes);
        if self.incomplete {
            output.extend(b"\n[cleanup output stopped before end of stream]\n");
        }
        output
    }
}

fn capture_cleanup_output(
    child: &mut Child,
    stop: Option<&seeddesk_wait::Flag>,
    attention: &seeddesk_wait::Wake,
    cancelled: impl Fn() -> bool,
) -> io::Result<Output> {
    let process = seeddesk_wait::Process::of_child(child)?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("capture cleanup stdout"))?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| io::Error::other("capture cleanup stderr"))?;
    set_nonblocking(stdout.as_raw_fd())?;
    set_nonblocking(stderr.as_raw_fd())?;
    let mut tails = [CleanupOutputTail::default(), CleanupOutputTail::default()];
    let mut ended = [false; 2];
    loop {
        attention.clear()?;
        if stop.is_some_and(seeddesk_wait::Flag::is_raised) || cancelled() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "cleanup cancelled",
            ));
        }
        for (index, reader) in [&mut stdout as &mut dyn Read, &mut stderr]
            .into_iter()
            .enumerate()
        {
            if !ended[index] {
                ended[index] = tails[index].drain(reader, 1)?;
            }
        }
        if child_exit_observed_without_reaping(child)? {
            // WNOWAIT pins the group identity through its last signal.
            kill_process_group(child);
            // The pipes are nonblocking: an inherited writer outside the
            // group cannot hold cleanup open. Drain queued output within the
            // existing post-termination budget and mark an unfinished stream.
            for (index, reader) in [&mut stdout as &mut dyn Read, &mut stderr]
                .into_iter()
                .enumerate()
            {
                if !ended[index] {
                    tails[index].incomplete = !tails[index].drain(
                        reader,
                        BUILD_BROKER_CANCEL_DRAIN_MAX_BYTES / BUILD_BROKER_IO_CHUNK_BYTES,
                    )?;
                }
            }
            let status = wait_observed_child(child)?;
            let [stdout, stderr] = tails;
            return Ok(Output {
                status,
                stdout: stdout.finish(),
                stderr: stderr.finish(),
            });
        }
        let mut events = vec![
            (process.as_fd(), seeddesk_wait::Interest::Readable),
            (attention.as_fd(), seeddesk_wait::Interest::Readable),
        ];
        if let Some(stop) = stop {
            events.push((stop.as_fd(), seeddesk_wait::Interest::Readable));
        }
        if !ended[0] {
            events.push((stdout.as_fd(), seeddesk_wait::Interest::Readable));
        }
        if !ended[1] {
            events.push((stderr.as_fd(), seeddesk_wait::Interest::Readable));
        }
        seeddesk_wait::first_ready(&events, &seeddesk_wait::Forever)?;
    }
}

fn configure_streams(
    command: &mut Command,
    [stdin, stdout, stderr]: [Option<Stdio>; 3],
    process_group: Option<libc::pid_t>,
) {
    if let Some(stdin) = stdin {
        command.stdin(stdin);
    }
    if let Some(stdout) = stdout {
        command.stdout(stdout);
    }
    if let Some(stderr) = stderr {
        command.stderr(stderr);
    }
    if let Some(group) = process_group {
        command.process_group(group);
    }
}

enum StartingSandbox<'a> {
    Built(&'a mut Command),
    Prepared(Box<Prepared<'a>>),
}

impl StartingSandbox<'_> {
    fn command(&mut self) -> &mut Command {
        match self {
            Self::Built(command) => command,
            Self::Prepared(prepared) => prepared.command(),
        }
    }

    fn spawn(self) -> io::Result<Child> {
        match self {
            Self::Built(command) => command.spawn(),
            Self::Prepared(prepared) => (*prepared).spawn(),
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    fn output(self) -> io::Result<Output> {
        match self {
            Self::Built(command) => command.output(),
            Self::Prepared(prepared) => (*prepared).output(),
        }
    }
}

/// Checks if an adopted process is bwrap or a nested PID namespace init (whose monitor died first
/// and reparented it here; no direct Child of this process is ever born into a nested namespace).
pub fn process_is_adopted_sandbox_member(pid: libc::pid_t) -> io::Result<bool> {
    let name = fs::read(format!("/proc/{pid}/comm"))?;
    if name == b"bwrap\n" || name == b"bwrap" {
        return Ok(true);
    }
    let status = fs::read_to_string(format!("/proc/{pid}/status"))?;
    Ok(status_names_a_nested_namespace_init(&status))
}

/// Whether a `/proc/PID/status` document describes the init of a PID
/// namespace below the reader's: its `NSpid` line lists the PID in every
/// namespace from the reader's inwards, and the innermost is 1.
pub fn status_names_a_nested_namespace_init(status: &str) -> bool {
    status
        .lines()
        .find_map(|line| line.strip_prefix("NSpid:"))
        .is_some_and(|pids| {
            let pids = pids.split_whitespace().collect::<Vec<_>>();
            pids.len() >= 2 && pids.last() == Some(&"1")
        })
}

/// Reaps only adopted bwrap or nested-namespace-init zombies using waitid(..., WNOWAIT) to peek
/// first, leaving registered Child PIDs and non-sandbox processes untouched for their waiters.
pub fn reap_adopted_sandbox_children_nonblocking(maximum: usize) -> usize {
    let Ok(supervised) = supervised_sandbox_children().try_lock() else {
        return 0;
    };
    if SANDBOX_SPAWNS_PENDING.load(Ordering::Relaxed) != 0 {
        // Registration (or a failed spawn's drop) ends the reservation and
        // wakes the owner to reap adopted zombies left in place here.
        return 0;
    }
    let mut reaped = 0;
    while reaped < maximum {
        let mut information = unsafe { std::mem::zeroed::<libc::siginfo_t>() };
        let result = unsafe {
            libc::waitid(
                libc::P_ALL,
                0,
                &mut information,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if result != 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return reaped;
        }
        let pid = unsafe { information.si_pid() };
        if pid == 0 || supervised.contains(&pid) {
            return reaped;
        }
        match process_is_adopted_sandbox_member(pid) {
            Ok(true) => {}
            Ok(false) => return reaped,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => return reaped,
        }
        let mut status = 0;
        let waited = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        if waited == pid {
            reaped += 1;
        } else if waited >= 0 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return reaped;
        }
    }
    reaped
}

pub fn terminated_child_reaper_state() -> Arc<TerminatedChildReaper> {
    static REAPER: OnceLock<Arc<TerminatedChildReaper>> = OnceLock::new();
    Arc::clone(REAPER.get_or_init(|| Arc::new(TerminatedChildReaper::default())))
}

/// Nonblocking reap of up to maximum children, returning true only when empty. Serializes waitpid
/// under the mutex so frontend poll and worker never race; returns false on contention to keep
/// polling/worker alive.
pub fn reap_terminated_children_nonblocking(
    reaper: &TerminatedChildReaper,
    maximum: usize,
) -> bool {
    reap_terminated_children(reaper, maximum, false)
}

fn reaper_lock<T>(mutex: &Mutex<T>, blocking: bool) -> Option<MutexGuard<'_, T>> {
    if blocking {
        return Some(
            mutex
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
    }
    match mutex.try_lock() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(error)) => Some(error.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

fn reap_terminated_children(
    reaper: &TerminatedChildReaper,
    maximum: usize,
    blocking: bool,
) -> bool {
    let Some(mut pending) = reaper_lock(&reaper.pending, blocking) else {
        return false;
    };
    if pending.is_empty() {
        return true;
    }
    let Some(mut administration) = reaper_lock(&reaper.administration, blocking) else {
        return false;
    };
    let Some(mut supervised) = reaper_lock(supervised_sandbox_children(), blocking) else {
        return false;
    };
    let batch = pending.keys().copied().take(maximum).collect::<Vec<_>>();
    let before = pending.len();
    for pid in batch {
        let mut status = 0;
        let waited = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        if waited == pid
            || (waited == -1 && io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD))
        {
            // ECHILD means another legitimate waiter already reaped it.
            // Every other result keeps the child and its lock ownership.
            pending.remove(&pid);
            administration.remove(&pid);
            supervised.remove(&pid);
        }
    }
    let empty = pending.is_empty();
    let reaped = pending.len() < before;
    drop(pending);
    if reaped {
        reaper.reaped.notify();
    }
    empty
}

pub fn terminated_child_reaper_loop(reaper: Arc<TerminatedChildReaper>) {
    // Subscribed before the first look, so a PID queued between a look and
    // the wait still wakes this worker.
    let queued = reaper.queued.subscribe();
    loop {
        // Only the worker waits for a contended mutex. A frontend/host poll
        // must return instead, and this worker must not spin on a readable
        // pidfd while a registry owner is still doing its bookkeeping.
        reap_terminated_children(&reaper, MAX_CHILD_REAPS_PER_WORKER_POLL, true);
        let Ok(pending) = reaper.pending.lock() else {
            reaper.running.store(false, Ordering::Release);
            return;
        };
        if pending.is_empty() {
            // Change state while holding the same mutex an enqueuer needs.
            // A PID inserted after this unlock observes `false` and starts a
            // fresh worker; one inserted before it is visible above.
            reaper.running.store(false, Ordering::Release);
            drop(pending);
            reaper.reaped.notify();
            return;
        }
        // pidfds pin each queued child until reaped so waiting wakes immediately on exit without
        // PID reuse; any child already reaped by another waiter is dropped on the next pass.
        let processes = pending
            .keys()
            .take(MAX_CHILD_REAPS_PER_WORKER_POLL)
            .filter_map(|&pid| u32::try_from(pid).ok())
            .map(seeddesk_wait::Process::pin)
            .collect::<io::Result<Vec<_>>>()
            .map(|processes| processes.into_iter().flatten().collect::<Vec<_>>());
        drop(pending);
        let waited = match (&queued, &processes) {
            (Ok(queued), Ok(processes)) => {
                let mut descriptors = processes
                    .iter()
                    .map(|process| (process.as_fd(), seeddesk_wait::Interest::Readable))
                    .collect::<Vec<_>>();
                descriptors.push((queued.as_fd(), seeddesk_wait::Interest::Readable));
                let waited = seeddesk_wait::first_ready(&descriptors, &seeddesk_wait::Forever);
                let _ = queued.clear();
                waited.map(|_| ())
            }
            (Err(error), _) | (_, Err(error)) => {
                Err(io::Error::new(error.kind(), error.to_string()))
            }
        };
        if waited.is_err() {
            // Without a descriptor to wait on — the process is out of them —
            // nothing announces an exit, so look again after a paced pause.
            #[allow(clippy::disallowed_methods)]
            // sleep: exempt descriptor exhaustion leaves no pidfd or wake to wait on
            let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(
                REAPER_RETRY_WITHOUT_DESCRIPTORS,
            ));
        }
    }
}

/// How long the reaper waits before looking again when it could not open the
/// descriptors that would have announced an exit.
const REAPER_RETRY_WITHOUT_DESCRIPTORS: Duration = Duration::from_millis(100);

pub fn try_start_terminated_child_reaper(
    reaper: Arc<TerminatedChildReaper>,
    spawn: impl FnOnce(Arc<TerminatedChildReaper>) -> io::Result<()>,
) -> io::Result<()> {
    if reaper
        .running
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Ok(());
    }
    match spawn(Arc::clone(&reaper)) {
        Ok(()) => Ok(()),
        Err(error) => {
            reaper.running.store(false, Ordering::Release);
            Err(error)
        }
    }
}

pub fn spawn_terminated_child_reaper(reaper: Arc<TerminatedChildReaper>) -> io::Result<()> {
    try_start_terminated_child_reaper(reaper, |reaper| {
        thread::Builder::new()
            .name("mutator-child-reaper".to_owned())
            .spawn(move || terminated_child_reaper_loop(reaper))
            .map(|_| ())
    })
}

pub fn queue_terminated_child_for_reaping(pid: libc::pid_t) {
    queue_terminated_child_holding(pid, Vec::new());
}

/// Queue a killed child for reaping together with the shares of the locks it
/// held as leases; the reaper drops them once it has reaped the child.
pub fn queue_terminated_child_holding(pid: libc::pid_t, shares: Vec<ChildShare>) {
    queue_terminated_child_holding_administration(pid, shares, None);
}

fn queue_terminated_child_holding_administration(
    pid: libc::pid_t,
    shares: Vec<ChildShare>,
    administration: Option<HeldFlock>,
) {
    let reaper = terminated_child_reaper_state();
    let mut pending = reaper
        .pending
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(administration) = administration {
        reaper
            .administration
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(pid, administration);
    }
    pending.entry(pid).or_default().extend(shares);
    drop(pending);
    reaper.queued.notify();
    if spawn_terminated_child_reaper(Arc::clone(&reaper)).is_err() {
        // Thread exhaustion is exactly when the UI must stay responsive. The
        // PID remains in the shared set; this bounded attempt and every later
        // frontend poll retry it and retry starting the worker.
        reap_terminated_children_nonblocking(&reaper, MAX_CHILD_REAPS_PER_FRONTEND_POLL);
    }
}

pub fn poll_terminated_child_reaper() {
    let reaper = terminated_child_reaper_state();
    if reap_terminated_children_nonblocking(&reaper, MAX_CHILD_REAPS_PER_FRONTEND_POLL) {
        return;
    }
    let _ = spawn_terminated_child_reaper(reaper);
}

/// Kill a group-leading child with everything it launched, and arrange for it
/// to be reaped without blocking this caller.
pub fn terminate_process_tree(child: &mut Child) {
    terminate_process_tree_with_reaper(child, queue_terminated_child_for_reaping);
}

/// [`terminate_process_tree`] for a child that holds locks as leases: their
/// `shares` stay with it until it is reaped.
pub fn terminate_process_tree_holding(child: &mut Child, shares: Vec<ChildShare>) {
    terminate_process_tree_with_reaper(child, |pid| {
        queue_terminated_child_holding(pid, shares);
    });
}

pub fn terminate_process_tree_with_reaper(child: &mut Child, queue_reap: impl FnOnce(libc::pid_t)) {
    let Ok(pid) = libc::pid_t::try_from(child.id()) else {
        return;
    };
    kill_process_group(child);
    let _ = child.kill();
    queue_reap(pid);
}

/// Retained build tail and authoritative gate log written before checking client connectedness, so
/// output emitted after a parked client disconnects is preserved identically to live output.
#[derive(Clone)]
pub struct RetainedBuildOutput {
    pub tail: Arc<Mutex<super::BuildOutput>>,
    pub log: Option<Arc<GateOutputLog>>,
    pub host_unusable: Arc<AtomicBool>,
}

/// Notified whenever a gate attempt's retained output grows, a park request
/// arrives, or an attempt retires: what anything waiting on one of those —
/// a test, above all — looks again on, instead of asking on a timer.
pub static GATE_ACTIVITY: seeddesk_wait::Signal = seeddesk_wait::Signal::new();

/// Waits until `condition` holds, asking it again whenever a gate's retained
/// output grows, a park request arrives or a gate retires, and panics with
/// `what` once `remaining` reports no hang-guard budget left.
#[cfg(any(test, feature = "test-support"))]
pub fn await_gate_activity_with(
    remaining: impl Fn() -> Option<std::time::Duration>,
    mut condition: impl FnMut() -> bool,
    what: impl Fn() -> String,
) {
    let activity = crate::gate::GATE_ACTIVITY.subscribe().unwrap();
    loop {
        if condition() {
            return;
        }
        assert!(remaining().is_some(), "{}", what());
        seeddesk_wait::ready(&*activity, seeddesk_wait::Interest::Readable, &remaining).unwrap();
        activity.clear().unwrap();
    }
}

#[cfg(test)]
pub fn await_gate_activity(
    deadline: std::time::Instant,
    condition: impl FnMut() -> bool,
    what: impl Fn() -> String,
) {
    await_gate_activity_with(
        || seeddesk_test_seal::hang_guard::remaining(deadline),
        condition,
        what,
    );
}

impl RetainedBuildOutput {
    fn retain(&self, frame_kind: u8, bytes: &[u8]) {
        if let Ok(mut output) = self.tail.lock() {
            output.retain(usize::from(frame_kind == BUILD_FRAME_STDERR), bytes);
        }
        GATE_ACTIVITY.notify();
        if let Some(log) = &self.log {
            let stream = if frame_kind == BUILD_FRAME_STDERR {
                GateLogStream::Stderr
            } else {
                GateLogStream::Stdout
            };
            log.append(stream, bytes);
        }
    }
}

#[derive(Clone)]
pub struct BuildOutputRelay {
    pub writer: Arc<Mutex<UnixStream>>,
    pub connected: Arc<AtomicBool>,
    pub detached: Arc<AtomicBool>,
    pub client_disconnected: Arc<AtomicBool>,
}

pub fn spawn_build_output_pump(
    mut reader: impl Read + AsRawFd + AsFd + Send + 'static,
    frame_kind: u8,
    relay: BuildOutputRelay,
    cancellation: Arc<seeddesk_wait::Flag>,
    output: RetainedBuildOutput,
) -> Result<seeddesk_wait::Thread<()>> {
    let BuildOutputRelay {
        writer,
        connected,
        detached,
        client_disconnected,
    } = relay;
    set_nonblocking(reader.as_raw_fd()).context("make Mutator build output nonblocking")?;
    seeddesk_wait::spawn(
        thread::Builder::new().name("mutator-build-output".to_owned()),
        move || {
            let mut buffer = [0_u8; BUILD_BROKER_IO_CHUNK_BYTES];
            let mut drained_after_cancellation = 0_usize;
            let mut host_condition =
                seeddesk_workflow::gate_checkpoint::HostConditionOutput::default();
            loop {
                let count = match reader.read(&mut buffer) {
                    Ok(0) => return,
                    Ok(count) => count,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        if cancellation.is_raised() {
                            return;
                        }
                        if seeddesk_wait::first_ready(
                            &[
                                (reader.as_fd(), seeddesk_wait::Interest::Readable),
                                (cancellation.as_fd(), seeddesk_wait::Interest::Readable),
                            ],
                            &seeddesk_wait::Forever,
                        )
                        .is_err()
                        {
                            connected.store(false, Ordering::Release);
                            return;
                        }
                        continue;
                    }
                    Err(_) => {
                        connected.store(false, Ordering::Release);
                        return;
                    }
                };
                host_condition.observe(&buffer[..count]);
                if host_condition.observed {
                    output.host_unusable.store(true, Ordering::Release);
                }
                output.retain(frame_kind, &buffer[..count]);
                if cancellation.is_raised() {
                    let remaining = BUILD_BROKER_CANCEL_DRAIN_MAX_BYTES
                        .saturating_sub(drained_after_cancellation);
                    if remaining == 0 {
                        return;
                    }
                    // A nonblocking read can race the cancellation store. The
                    // bytes it already returned belong to the completed
                    // build; relay the bounded prefix before retiring.
                    let count = count.min(remaining);
                    drained_after_cancellation = drained_after_cancellation.saturating_add(count);
                    if detached.load(Ordering::Acquire) {
                        if drained_after_cancellation >= BUILD_BROKER_CANCEL_DRAIN_MAX_BYTES {
                            return;
                        }
                        continue;
                    }
                    let result = writer.lock().map_err(|_| ()).and_then(|mut writer| {
                        write_build_frame(&mut *writer, frame_kind, &buffer[..count])
                            .map_err(|_| ())
                    });
                    if result.is_err() {
                        connected.store(false, Ordering::Release);
                        if !detached.swap(true, Ordering::AcqRel) {
                            client_disconnected.store(true, Ordering::Release);
                            GATE_ACTIVITY.notify();
                        }
                    }
                    if drained_after_cancellation >= BUILD_BROKER_CANCEL_DRAIN_MAX_BYTES {
                        return;
                    }
                    continue;
                }
                if detached.load(Ordering::Acquire) {
                    continue;
                }
                let result = writer.lock().map_err(|_| ()).and_then(|mut writer| {
                    write_build_frame(&mut *writer, frame_kind, &buffer[..count]).map_err(|_| ())
                });
                if result.is_err() {
                    // Client disconnect transfers the wait to the broker: keep draining into
                    // retained tail/log so the child never blocks on a full pipe and no output is
                    // lost.
                    connected.store(false, Ordering::Release);
                    if !detached.swap(true, Ordering::AcqRel) {
                        client_disconnected.store(true, Ordering::Release);
                        GATE_ACTIVITY.notify();
                    }
                }
            }
        },
    )
    .context("start Mutator build output relay")
}

pub fn retain_output_tail(output: &mut super::BuildOutput, bytes: &[u8]) {
    output.retain(0, bytes);
}

pub fn terminate_process_tree_holding_administration(
    child: &mut Child,
    shares: Vec<ChildShare>,
    administration: Option<HeldFlock>,
) {
    terminate_process_tree_with_reaper(child, |pid| {
        queue_terminated_child_holding_administration(pid, shares, administration)
    });
}
