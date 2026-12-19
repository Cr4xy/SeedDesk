//! Bounded subprocess execution and inherited-descriptor control.

use crate::await_child_exit_without_reaping;
use crate::host_pressure;
use crate::inherit_file_descriptors;
use crate::inheriting_launch;
use crate::kill_process_group;
use crate::register_sandbox_spawn;
use crate::spawn_parent_fenced_sandbox_child;
use crate::terminate_process_tree;
use crate::terminate_process_tree_holding;
use crate::wait_observed_child;
use crate::ParentFencedCommand;
use crate::CHAT_HOST_PROCESS_LEASE_FD;
use anyhow::{bail, Context, Result};
use seeddesk_core::lock_diagnostics::{ChildShare, HeldFlock};
use seeddesk_core::spawner::{ChildCommand, Slot};
use seeddesk_core::{system::kernel_overflow_uid, system::owner_is_immutable_root_within};
use std::{
    ffi::OsStr,
    fs::{self},
    io::{self, Read, Write},
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, RawFd},
        unix::{
            fs::{MetadataExt, PermissionsExt},
            process::CommandExt,
        },
    },
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    sync::{atomic::Ordering, Arc},
    thread,
    time::Duration,
};

const QUIET_COMMAND: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.quiet_command");
pub const BOUNDED_COMMAND: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.bounded_command");

pub fn command_stdout_with_timeout(
    command: &mut Command,
    description: &str,
    timeout: Duration,
) -> Result<String> {
    command_stdout_with_timeout_and_descriptors(
        command,
        description,
        timeout,
        AuxiliaryDescriptors::default(),
    )
}

pub fn command_stdout_with_timeout_and_descriptors(
    command: &mut Command,
    description: &str,
    timeout: Duration,
    descriptors: AuxiliaryDescriptors<'_>,
) -> Result<String> {
    contained_command_stdout(command, description, timeout, descriptors, ProcView::Shared)
}

/// The same bounded run for a command that builds PID namespaces of its own,
/// given a `/proc` of its namespace ([`ProcView::Own`]).
pub fn command_stdout_with_own_proc(
    command: &mut Command,
    description: &str,
    timeout: Duration,
    descriptors: AuxiliaryDescriptors<'_>,
) -> Result<String> {
    contained_command_stdout(command, description, timeout, descriptors, ProcView::Own)
}

fn contained_command_stdout(
    command: &mut Command,
    description: &str,
    timeout: Duration,
    descriptors: AuxiliaryDescriptors<'_>,
    proc: ProcView,
) -> Result<String> {
    command.stdin(Stdio::null());
    let cancellation = command_cancellation()?;
    let child = spawn_leased_sandbox(command, description, false, descriptors, proc)?;
    let output = collect_bounded_command_output(
        child,
        description,
        timeout,
        MAX_AUXILIARY_COMMAND_STDOUT_BYTES,
        cancellation,
    )?;
    successful_command_stdout(output, description)
}

/// Writes `input` then closes stdin so the command sees EOF; uses a nonblocking, deadline-cancelled
/// writer so a descendant keeping stdin open without reading cannot strand the caller. Avoids
/// exposing bounded requests in process lists.
pub fn command_stdout_with_input(
    command: &mut Command,
    description: &str,
    input: &[u8],
    timeout: Duration,
) -> Result<String> {
    command.stdin(Stdio::piped());
    let cancellation = command_cancellation()?;
    let mut child = spawn_bounded_command(command, description, true)?;
    let writer =
        spawn_bounded_command_input(&mut child, description, input, Arc::clone(&cancellation))?;
    let output = collect_bounded_command_output(
        LeasedChild::without_leases(child),
        description,
        timeout,
        MAX_AUXILIARY_COMMAND_STDOUT_BYTES,
        cancellation,
    );
    let writer = writer
        .join()
        .map_err(|_| anyhow::anyhow!("{description} input writer panicked"))?;
    // Check `output?` before `writer?`: a timeout closes stdin and causes a secondary BrokenPipe in
    // the writer.
    let output = output?;
    writer?;
    successful_command_stdout(output, description)
}

pub fn command_bytes_with_input(
    command: &mut Command,
    description: &str,
    input: &[u8],
    timeout: Duration,
    maximum_stdout: usize,
) -> Result<Vec<u8>> {
    command.stdin(Stdio::piped());
    let cancellation = command_cancellation()?;
    let mut child = spawn_bounded_command(command, description, true)?;
    let writer =
        spawn_bounded_command_input(&mut child, description, input, Arc::clone(&cancellation))?;
    let output = collect_bounded_command_output(
        LeasedChild::without_leases(child),
        description,
        timeout,
        maximum_stdout,
        cancellation,
    );
    let writer = writer
        .join()
        .map_err(|_| anyhow::anyhow!("{description} input writer panicked"))?;
    let output = output?;
    writer?;
    if !output.status.success() {
        return Err(command_failure(description, &output));
    }
    Ok(output.stdout)
}

pub fn run_quiet_command_with_timeout(
    command: &mut Command,
    description: &str,
    timeout: Duration,
) -> Result<()> {
    let status = quiet_command_status_with_timeout(command, description, timeout)?;
    if !status.success() {
        bail!("{description} failed with {status}");
    }
    Ok(())
}

pub(super) fn quiet_command_status_with_timeout(
    command: &mut Command,
    description: &str,
    timeout: Duration,
) -> Result<std::process::ExitStatus> {
    let mut isolated = isolated_auxiliary_command(command)?;
    isolated
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    let mut child = spawn_parent_fenced_sandbox_child(&mut isolated)
        .with_context(|| format!("run {description}"))?;
    let budget = host_pressure::dilated(timeout);
    match await_child_exit_without_reaping(&child, &QUIET_COMMAND.within(budget)) {
        Ok(true) => {
            kill_process_group(&child);
            let status = wait_observed_child(&mut child)
                .with_context(|| format!("reap completed {description}"))?;
            Ok(status)
        }
        Ok(false) => {
            terminate_process_tree(&mut child);
            bail!(
                "{}",
                host_pressure::timeout_report(description, timeout, budget)
            );
        }
        Err(error) => {
            terminate_process_tree(&mut child);
            Err(error).with_context(|| format!("observe {description}"))
        }
    }
}

pub const MAX_AUXILIARY_COMMAND_STDOUT_BYTES: usize = 16 * 1024 * 1024;
pub(super) const MAX_AUXILIARY_COMMAND_STDERR_BYTES: usize = 1024 * 1024;
pub const MAX_AUXILIARY_COMMAND_INPUT_BYTES: usize = 1024 * 1024;

#[derive(Debug)]
pub struct BoundedCommandOutput {
    pub status: std::process::ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

pub type BoundedCommandRead = io::Result<(Vec<u8>, bool)>;
pub type BoundedCommandReader = thread::JoinHandle<BoundedCommandRead>;

/// Rebuild an auxiliary command beneath a private PID namespace.
///
/// Killing a Unix process group is not a complete ownership boundary: a child
/// can call `setsid(2)` and keep pipes, locks, or repository state alive after
/// its apparent parent has completed. The command therefore runs in a PID
/// namespace of its own, beneath an init ([`NAMESPACE_INIT`]) that waits for
/// it and answers its exit status. The moment the command exits the init
/// does too, and the kernel kills everything that namespace still holds,
/// whatever session or group it moved to. The monitor waiting for the init
/// dies with the Mutator thread that started it (`setpriv --pdeathsig`) and
/// takes the namespace with it (`unshare --kill-child`), so nothing outlives
/// the Mutator either. It is a [`ParentFencedCommand`], so the monitor checks
/// that thread's process is still its parent before it builds anything, and
/// the command is spawned without copying the Mutator's address space.
///
/// The command is never that init itself. A program commonly reads a parent
/// of PID 1 as its own parent having died — the merge manager refuses to
/// start Git under one — so a command that was PID 1 would make every child
/// it starts believe it orphaned at birth.
///
/// That PID namespace, and the user namespace that lets an ordinary user
/// create it, are the only namespaces an ordinary command is given ([`ProcView`]
/// names the one exception). Bubblewrap built the same boundary but always
/// unshares a mount namespace as well, and creating and tearing one down takes
/// the kernel's host-wide mount lock and expedited RCU grace periods:
/// while a Flake Gate started thousands of sandboxes, an empty
/// Bubblewrap took 0.7–2 s instead of 2 ms, and every Mutator Git read waited
/// behind it. Neither namespace made here takes that lock, so a command no
/// longer waits for how many sandboxes other jobs are creating.
///
/// The command keeps the Mutator's mounts and `/proc`. Processes outside its
/// namespace stay listed there, but no PID it can pass to `kill(2)` or
/// `ptrace(2)` names one, because a PID names a process only inside the
/// caller's namespace. It starts a session of its own, runs with
/// `no_new_privs`, so neither a setuid program nor a file capability raises
/// it, and holds none of the capabilities its user namespace granted, because
/// an `exec` as an ordinary user drops them.
///
/// Where this account may run SeedDesk's user-namespace entry, the monitor
/// starts through it: Ubuntu's AppArmor otherwise refuses the user namespace.
/// The entry only `exec`s, so the monitor stays the process that was spawned.
pub fn isolated_auxiliary_command(command: &Command) -> Result<ParentFencedCommand> {
    let mut isolated = sandboxed_auxiliary_command(command, ProcView::Shared)?;
    inherit_file_descriptors(&mut isolated, &auxiliary_lease_descriptors(&[]));
    Ok(isolated)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProcView {
    /// Shares the Mutator's `/proc` to avoid a mount namespace; `/proc` lists the Mutator's PID
    /// namespace rather than the child's, so commands cannot look up their own `fork` descendants
    /// there.
    Shared,
    /// Mount private /proc (paying mount-lock cost) for commands like Bubblewrap that look up child
    /// PIDs under /proc/<pid>/ns.
    Own,
}

pub(crate) fn auxiliary_lease_descriptors(explicit: &[RawFd]) -> Vec<RawFd> {
    let mut descriptors = explicit.to_vec();
    let host = CHAT_HOST_PROCESS_LEASE_FD.load(Ordering::Acquire);
    if host >= 0 && !descriptors.contains(&host) {
        descriptors.push(host);
    }
    descriptors
}

/// Trust a sandbox program — `/usr/bin/bwrap`, one of the
/// [`CONTAINMENT_PROGRAMS`], or the user-namespace entry — only when its
/// owner is a UID this process cannot become, and when nothing but that owner
/// may rewrite it.
///
/// Outside a user namespace that owner is `root`, and the plain `uid == 0`
/// reading is the whole answer. But every sandbox built here is a candidate
/// parent for another one: a brokered `make check` runs the entire acceptance
/// gate inside one, and the gate's own tests then build nested sandboxes. A
/// user namespace maps only the invoking UID, so the kernel reports the
/// unmapped owner of that same root-owned file as the overflow UID, and a
/// literal `uid == 0` requirement can never hold once nested — it refused
/// every nested sandbox rather than any untrusted file.
///
/// An unmapped owner carries the guarantee this check exists for, and more of
/// it: no process in this namespace can become that owner, and `chown(2)`
/// cannot reach it either. The reading only means "unmapped" while the
/// overflow UID is itself unmapped, so where the namespace maps it — the
/// initial one maps every UID — `65534` is an ordinary account again and only
/// a literal root owner is trusted.
pub fn require_trusted_sandbox_executable(path: &Path) -> Result<()> {
    let metadata =
        fs::metadata(path).with_context(|| format!("inspect required {}", path.display()))?;
    let uid_map = fs::read_to_string("/proc/self/uid_map").ok();
    if !metadata.is_file()
        || metadata.permissions().mode() & 0o111 == 0
        || !owner_is_immutable_root_within(
            metadata.uid(),
            kernel_overflow_uid(),
            uid_map.as_deref(),
        )
        || metadata.permissions().mode() & 0o022 != 0
    {
        bail!(
            "{} is not a trusted regular executable file",
            path.display()
        );
    }
    Ok(())
}

#[derive(Clone, Copy, Default)]
pub struct AuxiliaryDescriptors<'a> {
    /// Lock leases held for the command's exact lifetime: kept in the child handle until reaped and
    /// inherited across `exec` so leases survive parent exit while an intact holder unlocks once
    /// the child exits.
    pub leases: &'a [&'a HeldFlock],
    /// Descriptors placed at exact `Slot`s for `/proc/self/fd` resolution so the child sees the
    /// same inode inside its PID namespace. Never pass locks here—locks belong in `leases`.
    pub opened: &'a [(BorrowedFd<'a>, Slot)],
}

impl<'a> AuxiliaryDescriptors<'a> {
    pub fn leases(leases: &'a [&'a HeldFlock]) -> Self {
        Self {
            leases,
            opened: &[],
        }
    }

    pub fn opened(opened: &'a [(BorrowedFd<'a>, Slot)]) -> Self {
        Self {
            leases: &[],
            opened,
        }
    }
}

/// Prepares a launch with `opened` slots without spawning so tests can attach hooks first; `leases`
/// are only given via spawn, which retains their shares.
#[cfg(any(test, feature = "test-support"))]
pub fn isolated_auxiliary_launch<'a>(
    command: &Command,
    opened: &[(BorrowedFd<'a>, Slot)],
) -> Result<ChildCommand<'a>> {
    let isolated = sandboxed_auxiliary_command(command, ProcView::Shared)?;
    Ok(contained_launch(
        &isolated,
        &auxiliary_lease_descriptors(&[]),
        opened,
    ))
}

/// Exec chain for command containment: parent-death monitor, `unshare` (user/PID namespaces),
/// namespace-init shell, and `setsid`. `ParentFencedCommand` relies on the 1st and 3rd entries, so
/// trusting this list trusts the fence. [`trusted_monitor`] adds the user-namespace entry where the
/// host has one.
pub const CONTAINMENT_PROGRAMS: [&str; 4] = [
    crate::PARENT_FENCE_SETPRIV,
    "/usr/bin/unshare",
    crate::PARENT_FENCE_SHELL,
    "/usr/bin/setsid",
];

/// The script the shell that is a contained command's PID namespace init
/// runs: start the command, wait for it, and exit with its status.
///
/// An init inherits every process orphaned inside its namespace, so it has to
/// reap whatever it is handed and keep waiting for the one child that
/// answers. A shell waiting for a foreground command does exactly that: it
/// waits for any child and discards those that are not its own job.
/// `setsid --fork --wait` did not: its single `wait(2)` took the first child
/// to exit as the command, and when an orphan — the intermediate process
/// every Bubblewrap sandbox leaves behind, say — exited first, it reported
/// `setsid: wait` and exited, and the kernel killed the command with it. That
/// is how publishing a preview, whose controller probes every executable in a
/// sandbox, failed every press of Try this version.
///
/// The `exit` keeps the command from being the script's last word: a shell
/// executes its last command in place of itself, and the command would be
/// PID 1 again. Started by this shell, `setsid` is never a process group
/// leader, so it moves the command into a session of its own without forking.
const NAMESPACE_INIT: &str = "\"$@\"; exit \"$?\"";

/// The start of the monitor's `setpriv`, through the user-namespace entry at `entry` where this
/// account may run it, once everything the containment executes is trusted.
pub(super) fn trusted_monitor(entry: &Path) -> Result<Command> {
    let monitor = seeddesk_core::sandbox::namespace_command_at(entry, crate::PARENT_FENCE_SETPRIV);
    if monitor.get_program() != crate::PARENT_FENCE_SETPRIV {
        require_trusted_sandbox_executable(Path::new(monitor.get_program()))?;
    }
    for program in CONTAINMENT_PROGRAMS {
        require_trusted_sandbox_executable(Path::new(program))?;
    }
    Ok(monitor)
}

/// Builds containment for `command` before descriptors are attached: lease-only launches inherit
/// FDs at their original numbers (`inherit_file_descriptors`), whereas `opened` slots require
/// `contained_launch`.
fn sandboxed_auxiliary_command(command: &Command, proc: ProcView) -> Result<ParentFencedCommand> {
    let monitor = trusted_monitor(Path::new(seeddesk_core::sandbox::USER_NAMESPACE_EXEC))?;
    Ok(contained_by(monitor, command, proc))
}

pub(super) fn contained_by(
    monitor: Command,
    command: &Command,
    proc: ProcView,
) -> ParentFencedCommand {
    let [_, unshare, init, setsid] = CONTAINMENT_PROGRAMS;
    let program = command.get_program().to_os_string();
    let arguments = command
        .get_args()
        .map(OsStr::to_os_string)
        .collect::<Vec<_>>();
    let environment = command
        .get_envs()
        .map(|(name, value)| (name.to_os_string(), value.map(OsStr::to_os_string)))
        .collect::<Vec<_>>();
    // Parent-death signal and parent check occur before `unshare` execs, so the monitor dies if the
    // spawning thread exits; `--kill-child` then kills namespace init and every process in the
    // namespace.
    let mut isolated = ParentFencedCommand::new(monitor, &["--no-new-privs"], unshare);
    isolated.args(["--user", "--map-current-user", "--pid"]);
    if proc == ProcView::Own {
        // Mounted by the namespace's first process, so it lists that
        // namespace; the mount namespace it implies is private to it.
        isolated.arg("--mount-proc");
    }
    isolated.args([
        "--kill-child=SIGKILL",
        "--",
        init,
        "-c",
        NAMESPACE_INIT,
        "seeddesk-namespace-init",
        setsid,
        "--",
    ]);
    isolated.arg(program).args(&arguments);
    if let Some(directory) = command.get_current_dir() {
        isolated.current_dir(directory);
    }
    for (name, value) in environment {
        match value {
            Some(value) => {
                isolated.env(name, value);
            }
            None => {
                isolated.env_remove(name);
            }
        }
    }
    isolated
}

/// Starts `isolated` via spawner with `opened` at their exact `Slot`s and `leases` kept above all
/// slots so slot placement never clobbers a lease; every intermediate wrapper `exec`s so FD numbers
/// reach the command intact.
pub(super) fn contained_launch<'a>(
    isolated: &ParentFencedCommand,
    leases: &[RawFd],
    opened: &[(BorrowedFd<'a>, Slot)],
) -> ChildCommand<'a> {
    let mut launch = inheriting_launch(isolated);
    for &(descriptor, slot) in opened {
        launch.inherit(descriptor, slot);
    }
    for &lease in leases {
        // SAFETY: each lease is this process's held lock, open until the
        // command it is shared with has been spawned.
        launch.keep(unsafe { BorrowedFd::borrow_raw(lease) });
    }
    launch
}

pub fn spawn_bounded_command(
    command: &Command,
    description: &str,
    piped_input: bool,
) -> Result<Child> {
    spawn_bounded_sandbox(
        command,
        description,
        piped_input,
        &[],
        &[],
        ProcView::Shared,
    )
}

pub fn spawn_bounded_command_with_descriptors(
    command: &Command,
    description: &str,
    piped_input: bool,
    descriptors: AuxiliaryDescriptors<'_>,
) -> Result<LeasedChild> {
    spawn_leased_sandbox(
        command,
        description,
        piped_input,
        descriptors,
        ProcView::Shared,
    )
}

fn spawn_leased_sandbox(
    command: &Command,
    description: &str,
    piped_input: bool,
    descriptors: AuxiliaryDescriptors<'_>,
    proc: ProcView,
) -> Result<LeasedChild> {
    let administration = worktree_administration_for_command(command)?;
    let mut all_leases = descriptors.leases.to_vec();
    all_leases.extend(administration.as_ref());
    let descriptors = AuxiliaryDescriptors {
        leases: &all_leases,
        opened: descriptors.opened,
    };
    // The one place a lock is shared with a child: each share lives in the
    // handle below, which ends it only once the child is reaped.
    #[allow(clippy::disallowed_methods)]
    let (leases, shares): (Vec<RawFd>, Vec<ChildShare>) = descriptors
        .leases
        .iter()
        .map(|lease| lease.share_with_child())
        .unzip();
    let child = spawn_bounded_sandbox(
        command,
        description,
        piped_input,
        &leases,
        descriptors.opened,
        proc,
    )?;
    Ok(LeasedChild {
        child,
        shares,
        administration,
    })
}

fn spawn_bounded_sandbox(
    command: &Command,
    description: &str,
    piped_input: bool,
    leases: &[RawFd],
    opened: &[(BorrowedFd<'_>, Slot)],
    proc: ProcView,
) -> Result<Child> {
    let mut isolated = sandboxed_auxiliary_command(command, proc)?;
    // Both kinds must survive every `exec` on the way to the command.
    let leases = auxiliary_lease_descriptors(leases);
    let streams = |command: &mut Command| {
        command
            .stdin(if piped_input {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
    };
    if opened.is_empty() {
        inherit_file_descriptors(&mut isolated, &leases);
        streams(&mut isolated);
        return spawn_parent_fenced_sandbox_child(&mut isolated)
            .with_context(|| format!("run {description}"));
    }
    let launch = contained_launch(&isolated, &leases, opened);
    let mut prepared = launch
        .prepare()
        .with_context(|| format!("run {description}"))?;
    streams(prepared.command());
    register_sandbox_spawn(|| prepared.spawn()).with_context(|| format!("run {description}"))
}

/// Spawned command and its lock-lease shares, held until reaped (`wait` or reaper after
/// `terminate`). Dropping a child with live shares terminates it so shares neither outlive the
/// child nor drop while it still runs.
#[derive(Debug)]
pub struct LeasedChild {
    child: Child,
    shares: Vec<ChildShare>,
    administration: Option<HeldFlock>,
}

impl LeasedChild {
    fn without_leases(child: Child) -> Self {
        Self {
            child,
            shares: Vec::new(),
            administration: None,
        }
    }

    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        let status = wait_observed_child(&mut self.child);
        self.release_if_reaped(status.as_ref().map(|_| ()));
        status
    }

    /// Kill the child with everything it launched. Its shares go to the
    /// reaper with it and end when it is reaped.
    pub fn terminate(&mut self) {
        let shares = std::mem::take(&mut self.shares);
        if shares.is_empty() {
            terminate_process_tree(&mut self.child);
        } else if self.administration.is_some() {
            crate::gate::terminate_process_tree_holding_administration(
                &mut self.child,
                shares,
                self.administration.take(),
            );
        } else {
            terminate_process_tree_holding(&mut self.child, shares);
        }
    }

    /// End the shares once a wait answered that the child is gone: with its
    /// status, or with `ECHILD`, which says another waiter reaped it.
    fn release_if_reaped(&mut self, reaped: Result<(), &io::Error>) {
        if reaped.is_ok() || reaped.is_err_and(|error| error.raw_os_error() == Some(libc::ECHILD)) {
            self.shares.clear();
            self.administration = None;
        }
    }
}

impl std::ops::Deref for LeasedChild {
    type Target = Child;

    fn deref(&self) -> &Child {
        &self.child
    }
}

impl Drop for LeasedChild {
    fn drop(&mut self) {
        if !self.shares.is_empty() {
            self.terminate();
        }
    }
}

pub(super) fn spawn_bounded_command_input(
    child: &mut Child,
    description: &str,
    input: &[u8],
    cancellation: Arc<seeddesk_wait::Flag>,
) -> Result<thread::JoinHandle<Result<()>>> {
    if input.len() > MAX_AUXILIARY_COMMAND_INPUT_BYTES {
        terminate_process_tree(child);
        bail!(
            "{description} request exceeds the {MAX_AUXILIARY_COMMAND_INPUT_BYTES} byte command-input limit"
        );
    }
    match spawn_command_input(child, description, input, cancellation) {
        Ok(writer) => Ok(writer),
        Err(error) => {
            terminate_process_tree(child);
            Err(error)
        }
    }
}

fn spawn_command_input(
    child: &mut Child,
    description: &str,
    input: &[u8],
    cancellation: Arc<seeddesk_wait::Flag>,
) -> Result<thread::JoinHandle<Result<()>>> {
    let mut pipe = match child.stdin.take() {
        Some(pipe) => pipe,
        None => {
            bail!("{description} has no piped standard input");
        }
    };
    if let Err(error) = set_nonblocking(pipe.as_raw_fd()) {
        return Err(error).with_context(|| format!("make {description} input nonblocking"));
    }
    let input = input.to_vec();
    let description = description.to_owned();
    match thread::Builder::new()
        .name("mutator-command-input".to_owned())
        .spawn(move || {
            let mut written = 0;
            while written < input.len() {
                if cancellation.is_raised() {
                    bail!("{description} ended before accepting its complete request");
                }
                match pipe.write(&input[written..]) {
                    Ok(0) => bail!("{description} stopped accepting its request"),
                    Ok(count) => written += count,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        seeddesk_wait::first_ready(
                            &[
                                (pipe.as_fd(), seeddesk_wait::Interest::Writable),
                                (cancellation.as_fd(), seeddesk_wait::Interest::Readable),
                            ],
                            &seeddesk_wait::Forever,
                        )
                        .with_context(|| format!("wait to send {description} its request"))?;
                    }
                    Err(error) => {
                        return Err(error)
                            .with_context(|| format!("send {description} its request"));
                    }
                }
            }
            Ok(())
        }) {
        Ok(writer) => Ok(writer),
        Err(error) => Err(error).context("start bounded command input writer"),
    }
}

/// Capture ceilings are independent; excess bytes are drained and reported.
/// The caller owns the watchdog and cancellation policy.
pub struct CommandCapturePolicy {
    pub watchdog: seeddesk_core::clock::Watchdog,
    pub timeout: Duration,
    pub stdout_limit: usize,
    pub stderr_limit: usize,
}

pub struct CapturedCommandOutput {
    pub output: std::process::Output,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}

/// A failed capture keeps the bounded stderr its readers already collected.
/// Its display remains the original failure; diagnostics are read explicitly.
#[derive(Debug)]
pub struct CommandCaptureFailure {
    pub cause: anyhow::Error,
    pub stderr: Result<(Vec<u8>, bool), String>,
}

impl std::fmt::Display for CommandCaptureFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.cause, formatter)
    }
}

impl std::error::Error for CommandCaptureFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.cause.chain().nth(1)
    }
}

/// Run a contained helper with piped input and cancellable capture. All setup
/// and wait failures end the namespace and wake every pipe worker before any
/// join, including a writer blocked by a descendant that never reads stdin.
pub fn capture_command_with_input(
    command: &Command,
    description: &str,
    input: &[u8],
    policy: CommandCapturePolicy,
    descriptors: AuxiliaryDescriptors<'_>,
    ensure_running: impl FnMut() -> Result<()>,
) -> Result<CapturedCommandOutput> {
    capture_command_in_proc(
        command,
        description,
        input,
        policy,
        descriptors,
        ProcView::Shared,
        ensure_running,
    )
}

/// The same bounded, cancellable capture for a command that resolves its own
/// PID or descendants through `/proc`. Its procfs must name its PID namespace.
pub fn capture_command_with_input_and_own_proc(
    command: &Command,
    description: &str,
    input: &[u8],
    policy: CommandCapturePolicy,
    descriptors: AuxiliaryDescriptors<'_>,
    ensure_running: impl FnMut() -> Result<()>,
) -> Result<CapturedCommandOutput> {
    capture_command_in_proc(
        command,
        description,
        input,
        policy,
        descriptors,
        ProcView::Own,
        ensure_running,
    )
}

fn capture_command_in_proc(
    command: &Command,
    description: &str,
    input: &[u8],
    policy: CommandCapturePolicy,
    descriptors: AuxiliaryDescriptors<'_>,
    proc: ProcView,
    mut ensure_running: impl FnMut() -> Result<()>,
) -> Result<CapturedCommandOutput> {
    let cancellation = command_cancellation()?;
    let mut child =
        spawn_leased_sandbox(command, description, !input.is_empty(), descriptors, proc)?;
    let mut writer = None;
    let mut stdout_reader = None;
    let mut stderr_reader = None;
    let status = (|| {
        if !input.is_empty() {
            writer = Some(spawn_command_input(
                &mut child.child,
                description,
                input,
                Arc::clone(&cancellation),
            )?);
        }
        let stdout = child
            .child
            .stdout
            .take()
            .context("helper has no piped stdout")?;
        stdout_reader = Some(spawn_bounded_command_reader(
            stdout,
            policy.stdout_limit,
            "stdout",
            Arc::clone(&cancellation),
        )?);
        let stderr = child
            .child
            .stderr
            .take()
            .context("helper has no piped stderr")?;
        stderr_reader = Some(spawn_bounded_command_reader(
            stderr,
            policy.stderr_limit,
            "stderr",
            Arc::clone(&cancellation),
        )?);
        let deadline = policy.watchdog.deadline(policy.timeout);
        let process = seeddesk_wait::Process::of_child(&child)?;
        loop {
            ensure_running()?;
            if process.wait(
                &policy
                    .watchdog
                    .until(deadline.min(policy.watchdog.now() + Duration::from_millis(25))),
            )? {
                // Keep the zombie pinning its PID until its tree is signalled.
                kill_process_group(&child);
                return child.wait().with_context(|| format!("reap {description}"));
            }
            if policy.watchdog.expired(deadline) {
                bail!(
                    "{description} did not finish within {} seconds",
                    policy.timeout.as_secs()
                );
            }
        }
    })();
    cancellation.raise();
    if status.is_err() {
        child.terminate();
    }
    // Join all workers even when an earlier join fails. Their only waits are
    // nonblocking descriptor waits also watching this one cancellation flag.
    let input_result = writer
        .map(|worker| {
            worker
                .join()
                .map_err(|_| anyhow::anyhow!("{description} input writer panicked"))
                .and_then(|result| result)
        })
        .unwrap_or(Ok(()));
    let stdout = stdout_reader.map(|worker| {
        worker
            .join()
            .map_err(|_| anyhow::anyhow!("{description} stdout reader panicked"))
            .and_then(|result| result.map_err(Into::into))
    });
    let stderr = stderr_reader.map(|worker| {
        worker
            .join()
            .map_err(|_| anyhow::anyhow!("{description} stderr reader panicked"))
            .and_then(|result| result.map_err(Into::into))
    });
    let status = match status {
        Ok(status) => status,
        Err(cause) => {
            let stderr = stderr
                .unwrap_or_else(|| Err(anyhow::anyhow!("helper has no stderr reader")))
                .map_err(|error| format!("{error:#}"));
            return Err(anyhow::Error::new(CommandCaptureFailure { cause, stderr }))
                .with_context(|| format!("run {description}"));
        }
    };
    input_result?;
    let (stdout, stdout_truncated) = stdout.context("helper has no stdout reader")??;
    let (stderr, stderr_truncated) = stderr.context("helper has no stderr reader")??;
    Ok(CapturedCommandOutput {
        output: std::process::Output {
            status,
            stdout,
            stderr,
        },
        stdout_truncated,
        stderr_truncated,
    })
}

pub fn bounded_command_output(
    command: &mut Command,
    description: &str,
    timeout: Duration,
    maximum_stdout: usize,
) -> Result<BoundedCommandOutput> {
    bounded_command_output_with_descriptors(
        command,
        description,
        timeout,
        maximum_stdout,
        AuxiliaryDescriptors::default(),
    )
}

pub fn bounded_command_output_with_descriptors(
    command: &mut Command,
    description: &str,
    timeout: Duration,
    maximum_stdout: usize,
    descriptors: AuxiliaryDescriptors<'_>,
) -> Result<BoundedCommandOutput> {
    let cancellation = command_cancellation()?;
    let child = spawn_bounded_command_with_descriptors(command, description, false, descriptors)?;
    collect_bounded_command_output(child, description, timeout, maximum_stdout, cancellation)
}

/// [`bounded_command_output_with_descriptors`] for a command that builds PID
/// namespaces of its own, such as a program in the shared tool sandbox,
/// given a `/proc` of its namespace ([`ProcView::Own`]).
pub fn bounded_command_output_with_own_proc(
    command: &mut Command,
    description: &str,
    timeout: Duration,
    maximum_stdout: usize,
    descriptors: AuxiliaryDescriptors<'_>,
) -> Result<BoundedCommandOutput> {
    let cancellation = command_cancellation()?;
    let child = spawn_leased_sandbox(command, description, false, descriptors, ProcView::Own)?;
    collect_bounded_command_output(child, description, timeout, maximum_stdout, cancellation)
}

/// A read-only observation shares its caller's absolute deadline and cancel
/// flag. Containment, reader cleanup and child reaping match other commands;
/// no pressure dilation or fresh phase budget is added here.
pub fn command_stdout_until(
    command: &mut Command,
    description: &str,
    clock: seeddesk_core::clock::Watchdog,
    deadline: std::time::Instant,
    cancellation: Arc<seeddesk_wait::Flag>,
) -> Result<String> {
    anyhow::ensure!(
        !clock.expired(deadline) && !cancellation.is_raised(),
        "observation ended before its command started"
    );
    let child = spawn_bounded_command_with_descriptors(
        command,
        description,
        false,
        AuxiliaryDescriptors::default(),
    )?;
    // Pipe cancellation is per command: finishing one command must not cancel
    // later observations. A separate external flag ends the process wait.
    let pipes = command_cancellation()?;
    let maximum = MAX_AUXILIARY_COMMAND_STDOUT_BYTES;
    let (status, (stdout, overflow), stderr) = collect_command_output_until(
        child,
        description,
        clock.remaining(deadline),
        pipes,
        (Vec::new(), false),
        move |(retained, overflow): &mut (Vec<u8>, bool), chunk| {
            let keep = chunk.len().min(maximum.saturating_sub(retained.len()));
            retained.extend_from_slice(&chunk[..keep]);
            *overflow |= keep < chunk.len();
        },
        ((clock, deadline), cancellation),
    )?;
    anyhow::ensure!(!overflow, "observation command output exceeds its bound");
    successful_command_stdout(
        BoundedCommandOutput {
            status,
            stdout,
            stderr,
        },
        description,
    )
}

fn command_cancellation() -> Result<Arc<seeddesk_wait::Flag>> {
    Ok(Arc::new(
        seeddesk_wait::Flag::new().context("make a bounded command's cancellation")?,
    ))
}

/// Drain both pipes continuously while a bounded, group-leading child runs.
/// Waiting for exit before reading can deadlock as soon as either pipe fills;
/// retaining every byte can let a hostile hook or repository exhaust the UI.
pub(super) fn collect_bounded_command_output(
    child: LeasedChild,
    description: &str,
    timeout: Duration,
    maximum_stdout: usize,
    cancellation: Arc<seeddesk_wait::Flag>,
) -> Result<BoundedCommandOutput> {
    let (status, (stdout, overflow), stderr) = collect_command_output(
        child,
        description,
        timeout,
        cancellation,
        (Vec::with_capacity(maximum_stdout.min(64 * 1024)), false),
        move |(retained, overflow), chunk| {
            let keep = chunk
                .len()
                .min(maximum_stdout.saturating_sub(retained.len()));
            retained.extend_from_slice(&chunk[..keep]);
            *overflow |= keep < chunk.len();
        },
        None,
    )?;
    if overflow {
        bail!("{description} returned more than {maximum_stdout} bytes on stdout");
    }
    Ok(BoundedCommandOutput {
        status,
        stdout,
        stderr,
    })
}

pub fn streaming_command_stdout<T: Send + 'static>(
    command: &mut Command,
    description: &str,
    timeout: Duration,
    state: T,
    append: impl FnMut(&mut T, &[u8]) + Send + 'static,
) -> Result<(ExitStatus, T, Vec<u8>)> {
    streaming_command_stdout_with_descriptors(
        command,
        description,
        timeout,
        AuxiliaryDescriptors::default(),
        state,
        append,
    )
}

pub fn streaming_command_stdout_with_descriptors<T: Send + 'static>(
    command: &mut Command,
    description: &str,
    timeout: Duration,
    descriptors: AuxiliaryDescriptors<'_>,
    state: T,
    append: impl FnMut(&mut T, &[u8]) + Send + 'static,
) -> Result<(ExitStatus, T, Vec<u8>)> {
    let cancellation = command_cancellation()?;
    let child = spawn_bounded_command_with_descriptors(command, description, false, descriptors)?;
    collect_command_output(
        child,
        description,
        timeout,
        cancellation,
        state,
        append,
        None,
    )
}

/// Stream content returned for a control request on stdin. The input contains
/// identifiers, never document text; output accumulation follows the caller's
/// fallible policy instead of an arbitrary content-size ceiling.
pub fn streaming_command_stdout_with_input<T: Send + 'static>(
    command: &mut Command,
    description: &str,
    input: &[u8],
    timeout: Duration,
    state: T,
    append: impl FnMut(&mut T, &[u8]) + Send + 'static,
) -> Result<(ExitStatus, T, Vec<u8>)> {
    command.stdin(Stdio::piped());
    let cancellation = command_cancellation()?;
    let mut child = spawn_bounded_command_with_descriptors(
        command,
        description,
        true,
        AuxiliaryDescriptors::default(),
    )?;
    let writer = spawn_bounded_command_input(
        &mut child.child,
        description,
        input,
        Arc::clone(&cancellation),
    )?;
    let output = collect_command_output(
        child,
        description,
        timeout,
        cancellation,
        state,
        append,
        None,
    );
    let writer = writer
        .join()
        .map_err(|_| anyhow::anyhow!("{description} input writer panicked"))?;
    let output = output?;
    writer?;
    Ok(output)
}

/// Accumulate streamed command stdout with fallible allocation instead of a
/// fixed byte ceiling.
pub fn streaming_command_bytes(
    command: &mut Command,
    description: &str,
    timeout: Duration,
) -> Result<BoundedCommandOutput> {
    let (status, stdout, stderr) = streaming_command_stdout(
        command,
        description,
        timeout,
        Ok::<Vec<u8>, std::collections::TryReserveError>(Vec::new()),
        append_fallible_bytes,
    )?;
    let stdout = stdout.with_context(|| format!("Not enough memory to {description}"))?;
    Ok(BoundedCommandOutput {
        status,
        stdout,
        stderr,
    })
}

/// [`streaming_command_bytes`] delivering `input` on standard input.
pub fn streaming_command_bytes_with_input(
    command: &mut Command,
    description: &str,
    input: &[u8],
    timeout: Duration,
) -> Result<BoundedCommandOutput> {
    let (status, stdout, stderr) = streaming_command_stdout_with_input(
        command,
        description,
        input,
        timeout,
        Ok::<Vec<u8>, std::collections::TryReserveError>(Vec::new()),
        append_fallible_bytes,
    )?;
    let stdout = stdout.with_context(|| format!("Not enough memory to {description}"))?;
    Ok(BoundedCommandOutput {
        status,
        stdout,
        stderr,
    })
}

/// Split newline-terminated identifiers into contiguous slices whose encoded
/// bytes each stay within [`MAX_AUXILIARY_COMMAND_INPUT_BYTES`].
pub fn stdin_line_batches<S: AsRef<str>>(
    items: &[S],
) -> Result<Vec<(std::ops::Range<usize>, String)>> {
    let mut batches = Vec::new();
    let mut start = 0usize;
    let mut current = String::new();
    for (index, item) in items.iter().enumerate() {
        let line = item.as_ref();
        let needed = line
            .len()
            .checked_add(1)
            .context("command input item length overflowed")?;
        anyhow::ensure!(
            needed <= MAX_AUXILIARY_COMMAND_INPUT_BYTES,
            "a single command input item exceeds the {MAX_AUXILIARY_COMMAND_INPUT_BYTES}-byte limit"
        );
        if !current.is_empty()
            && current.len().saturating_add(needed) > MAX_AUXILIARY_COMMAND_INPUT_BYTES
        {
            batches.push((start..index, std::mem::take(&mut current)));
            start = index;
        }
        current
            .try_reserve(needed)
            .context("Not enough memory to prepare command input")?;
        current.push_str(line);
        current.push('\n');
    }
    if !current.is_empty() {
        batches.push((start..items.len(), current));
    }
    Ok(batches)
}

fn append_fallible_bytes(
    state: &mut std::result::Result<Vec<u8>, std::collections::TryReserveError>,
    chunk: &[u8],
) {
    if let Ok(bytes) = state {
        if let Err(error) = bytes.try_reserve(chunk.len()) {
            *state = Err(error);
        } else {
            bytes.extend_from_slice(chunk);
        }
    }
}

fn collect_command_output<T: Send + 'static>(
    child: LeasedChild,
    description: &str,
    timeout: Duration,
    cancellation: Arc<seeddesk_wait::Flag>,
    state: T,
    append: impl FnMut(&mut T, &[u8]) + Send + 'static,
    observation: Option<(seeddesk_core::clock::Watchdog, std::time::Instant)>,
) -> Result<(ExitStatus, T, Vec<u8>)> {
    let external = Arc::clone(&cancellation);
    collect_command_output_until(
        child,
        description,
        timeout,
        cancellation,
        state,
        append,
        (
            observation.unwrap_or_else(|| {
                let budget = host_pressure::dilated(timeout);
                (BOUNDED_COMMAND, BOUNDED_COMMAND.deadline(budget))
            }),
            external,
        ),
    )
}

fn collect_command_output_until<T: Send + 'static>(
    mut child: LeasedChild,
    description: &str,
    timeout: Duration,
    cancellation: Arc<seeddesk_wait::Flag>,
    state: T,
    append: impl FnMut(&mut T, &[u8]) + Send + 'static,
    observation: (
        (seeddesk_core::clock::Watchdog, std::time::Instant),
        Arc<seeddesk_wait::Flag>,
    ),
) -> Result<(ExitStatus, T, Vec<u8>)> {
    let stdout = match child.child.stdout.take() {
        Some(stdout) => stdout,
        None => {
            child.terminate();
            cancellation.raise();
            bail!("{description} has no piped stdout");
        }
    };
    let stderr = match child.child.stderr.take() {
        Some(stderr) => stderr,
        None => {
            child.terminate();
            cancellation.raise();
            bail!("{description} has no piped stderr");
        }
    };
    let stdout_thread =
        match spawn_command_reader(stdout, state, append, "stdout", Arc::clone(&cancellation)) {
            Ok(thread) => thread,
            Err(error) => {
                child.terminate();
                cancellation.raise();
                return Err(error);
            }
        };
    let stderr_thread = match spawn_bounded_command_reader(
        stderr,
        MAX_AUXILIARY_COMMAND_STDERR_BYTES,
        "stderr",
        Arc::clone(&cancellation),
    ) {
        Ok(thread) => thread,
        Err(error) => {
            child.terminate();
            cancellation.raise();
            let _ = stdout_thread.join();
            return Err(error);
        }
    };
    let ((clock, deadline), external) = observation;
    let budget = clock.remaining(deadline);
    let bound = clock.until(deadline);
    let terminal = seeddesk_wait::Process::of_child(&child).and_then(|process| {
        seeddesk_wait::first_ready(
            &[
                (process.as_fd(), seeddesk_wait::Interest::Readable),
                (external.as_fd(), seeddesk_wait::Interest::Readable),
            ],
            &bound,
        )
        .map(|ready| ready == Some(0))
    });
    let status = match terminal {
        Ok(true) => {
            // Keep the zombie pinning its PID until -pid is signalled so PID reuse cannot hit an
            // unrelated group.
            kill_process_group(&child);
            cancellation.raise();
            child
                .wait()
                .with_context(|| format!("reap completed {description}"))?
        }
        Ok(false) => {
            cancellation.raise();
            child.terminate();
            let _ = stdout_thread.join();
            let _ = stderr_thread.join();
            bail!(
                "{}",
                host_pressure::timeout_report(description, timeout, budget)
            );
        }
        Err(error) => {
            cancellation.raise();
            child.terminate();
            let _ = stdout_thread.join();
            let _ = stderr_thread.join();
            return Err(error).with_context(|| format!("observe {description}"));
        }
    };
    let stdout = stdout_thread
        .join()
        .map_err(|_| anyhow::anyhow!("{description} stdout reader panicked"))??;
    let (stderr, stderr_overflow) = stderr_thread
        .join()
        .map_err(|_| anyhow::anyhow!("{description} stderr reader panicked"))??;
    if stderr_overflow {
        bail!(
            "{description} returned more than {MAX_AUXILIARY_COMMAND_STDERR_BYTES} bytes on stderr"
        );
    }
    Ok((status, stdout, stderr))
}

pub fn spawn_bounded_command_reader(
    reader: impl Read + AsRawFd + AsFd + Send + 'static,
    maximum: usize,
    label: &'static str,
    cancellation: Arc<seeddesk_wait::Flag>,
) -> Result<BoundedCommandReader> {
    spawn_command_reader(
        reader,
        (Vec::with_capacity(maximum.min(64 * 1024)), false),
        move |(retained, overflow), chunk| {
            let keep = chunk.len().min(maximum.saturating_sub(retained.len()));
            retained.extend_from_slice(&chunk[..keep]);
            *overflow |= keep < chunk.len();
        },
        label,
        cancellation,
    )
}

fn spawn_command_reader<T: Send + 'static>(
    mut reader: impl Read + AsRawFd + AsFd + Send + 'static,
    mut state: T,
    mut append: impl FnMut(&mut T, &[u8]) + Send + 'static,
    label: &'static str,
    cancellation: Arc<seeddesk_wait::Flag>,
) -> Result<thread::JoinHandle<io::Result<T>>> {
    set_nonblocking(reader.as_raw_fd())
        .with_context(|| format!("make bounded command {label} nonblocking"))?;
    thread::Builder::new()
        .name(format!("mutator-command-{label}"))
        .spawn(move || {
            let mut chunk = [0_u8; 64 * 1024];
            let mut cancellation_drain = None;
            loop {
                // Drain only bytes already buffered at cancellation: immediate return truncates
                // under load, while draining until WouldBlock hangs on continuous writers.
                if cancellation_drain.is_none() && cancellation.is_raised() {
                    cancellation_drain = Some(pipe_available_bytes(reader.as_raw_fd())?);
                }
                if cancellation_drain == Some(0) {
                    return Ok(state);
                }
                let capacity = cancellation_drain.unwrap_or(chunk.len()).min(chunk.len());
                let read = match reader.read(&mut chunk[..capacity]) {
                    Ok(0) => return Ok(state),
                    Ok(read) => read,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        if cancellation_drain.is_some() {
                            return Ok(state);
                        }
                        seeddesk_wait::first_ready(
                            &[
                                (reader.as_fd(), seeddesk_wait::Interest::Readable),
                                (cancellation.as_fd(), seeddesk_wait::Interest::Readable),
                            ],
                            &seeddesk_wait::Forever,
                        )?;
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                append(&mut state, &chunk[..read]);
                if let Some(remaining) = &mut cancellation_drain {
                    *remaining = remaining.saturating_sub(read);
                }
            }
        })
        .with_context(|| format!("start bounded command {label} reader"))
}

pub(super) fn pipe_available_bytes(file: RawFd) -> io::Result<usize> {
    loop {
        let mut available = 0_i32;
        if unsafe { libc::ioctl(file, libc::FIONREAD, &mut available) } == 0 {
            return usize::try_from(available)
                .map_err(|_| io::Error::other("pipe reported a negative byte count"));
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

pub fn set_nonblocking(file: RawFd) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(file, libc::F_GETFL) };
    if flags == -1 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(file, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) fn successful_command_stdout(
    output: BoundedCommandOutput,
    description: &str,
) -> Result<String> {
    if !output.status.success() {
        return Err(command_failure(description, &output));
    }
    String::from_utf8(output.stdout)
        .with_context(|| format!("{description} returned non-UTF-8 output"))
}

pub fn command_failure(description: &str, output: &BoundedCommandOutput) -> anyhow::Error {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    anyhow::anyhow!(
        "{description} failed with {}{}",
        output.status,
        if stderr.is_empty() {
            String::new()
        } else {
            format!(": {stderr}")
        }
    )
}

fn worktree_administration_for_command(command: &Command) -> Result<Option<HeldFlock>> {
    let Some(repository) =
        seeddesk_core::lock_diagnostics::git_worktree_administration_repository(command)
    else {
        return Ok(None);
    };
    let common = seeddesk_agent_git::own_git_directory(&repository)?;
    Ok(Some(
        seeddesk_core::lock_diagnostics::git_worktree_administration_lock(&common)?,
    ))
}
