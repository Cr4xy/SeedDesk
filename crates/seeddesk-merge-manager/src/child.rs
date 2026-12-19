use super::*;

pub(super) fn run_managed_command(
    shared: &Shared,
    working_directory: &Path,
    program: &Path,
    arguments: impl IntoIterator<Item = OsString>,
    label: &str,
) -> Result<GitOutput> {
    run_managed_command_with_timeout(
        shared,
        working_directory,
        program,
        arguments,
        label,
        CONTROLLER_TIMEOUT,
    )
}

/// The same cleared-environment controller invocation, for an operation that
/// legitimately outlasts a probe.
pub(super) fn run_managed_command_with_timeout(
    shared: &Shared,
    working_directory: &Path,
    program: &Path,
    arguments: impl IntoIterator<Item = OsString>,
    label: &str,
    timeout: Duration,
) -> Result<GitOutput> {
    let mut command = Command::new(program);
    managed_environment(shared, &mut command, working_directory, arguments);
    run_supervised_capture(shared, &mut command, timeout, label)
}

/// Runs a cleared-environment controller command in SeedDesk's background group (via controller
/// self-enrollment when available) and at background niceness, for maintenance that must not
/// compete with the desktop.
pub(super) fn run_managed_background_command_with_timeout(
    shared: &Shared,
    working_directory: &Path,
    program: &Path,
    arguments: impl IntoIterator<Item = OsString>,
    label: &str,
    timeout: Duration,
) -> Result<GitOutput> {
    // A controller this session cannot verify leaves the niceness below.
    let mut command = seeddesk_core::gate_priority::background_work_command(program)
        .unwrap_or_else(|_| Command::new(program));
    managed_environment(shared, &mut command, working_directory, arguments);
    seeddesk_core::gate_priority::configure_background_work_priority(&mut command)
        .with_context(|| format!("set the background priority of {label}"))?;
    run_supervised_capture(shared, &mut command, timeout, label)
}

fn managed_environment(
    shared: &Shared,
    command: &mut Command,
    working_directory: &Path,
    arguments: impl IntoIterator<Item = OsString>,
) {
    configure_parent_death(command);
    command
        .env_clear()
        .args(arguments)
        .current_dir(working_directory)
        .env("HOME", "/nonexistent")
        .env("PATH", "/usr/bin:/bin")
        .env("SEEDDESK_PROJECT_ROOT", &shared.paths.repository_root)
        .env("TMPDIR", "/tmp")
        .stdin(Stdio::null());
    seeddesk_agent_git::remove_git_environment(command);
}

pub(super) fn configure_parent_death(command: &mut Command) {
    command.process_group(0);
    // SAFETY: pre_exec runs after fork in the child. prctl and getppid are
    // async-signal-safe Linux syscalls, and the closure allocates nothing.
    unsafe {
        command.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::getppid() == 1 {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "merge-manager parent exited before child setup",
                ));
            }
            Ok(())
        });
    }
}

pub(super) fn run_supervised_capture(
    shared: &Shared,
    command: &mut Command,
    timeout: Duration,
    label: &str,
) -> Result<GitOutput> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().with_context(|| format!("launch {label}"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("{label} stdout pipe is missing"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| anyhow!("{label} stderr pipe is missing"))?;
    let stdout_reader = bounded_capture_reader(stdout, MAX_DIAGNOSTIC_BYTES + 1);
    let stderr_reader = bounded_capture_reader(stderr, MAX_DIAGNOSTIC_BYTES + 1);
    let patience = Patience {
        watchdog: SUPERVISED_CHILD,
        budget: timeout,
    };
    let supervised = match wait_for_child(shared, &mut child, patience, label, None) {
        Ok(supervised) => supervised,
        Err(error) => {
            let termination_error = terminate_child_process_group(&mut child, label).err();
            let stdout_error = join_capture_reader(stdout_reader, label, "stdout").err();
            let stderr_error = join_capture_reader(stderr_reader, label, "stderr").err();
            let mut context = format!("supervise {label}");
            if let Some(cleanup_error) = termination_error {
                context.push_str(&format!(
                    "; terminating it after supervision failed also failed: {cleanup_error:#}"
                ));
            }
            if let Some(cleanup_error) = stdout_error {
                context.push_str(&format!(
                    "; joining its stdout reader also failed: {cleanup_error:#}"
                ));
            }
            if let Some(cleanup_error) = stderr_error {
                context.push_str(&format!(
                    "; joining its stderr reader also failed: {cleanup_error:#}"
                ));
            }
            return Err(error).context(context);
        }
    };
    let stdout = join_capture_reader(stdout_reader, label, "stdout")?;
    let stderr = join_capture_reader(stderr_reader, label, "stderr")?;
    if supervised.shutdown {
        bail!("{label} was terminated because the merge manager is shutting down");
    }
    if supervised.timed_out {
        bail!("{label} timed out after {} seconds", timeout.as_secs());
    }
    Ok(GitOutput {
        status: supervised.status,
        stdout: bounded_output(&stdout),
        stderr: bounded_output(&stderr),
    })
}

/// The patience for a bounded command: a real child that might never exit.
const BOUNDED_COMMAND: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("merge_manager.bounded_command");

/// The patience for a supervised child: a real child that might never exit.
const SUPERVISED_CHILD: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("merge_manager.supervised_child");

/// How long a supervised child may run, on the watchdog that names what it
/// is, so a test reads which patience each kind of child was given.
#[derive(Clone, Copy, Debug)]
pub(super) struct Patience {
    pub(super) watchdog: seeddesk_core::clock::Watchdog,
    pub(super) budget: Duration,
}

/// A validation prerequisite probe: a complete operation, sandbox included,
/// rather than one controller request.
pub(super) const VALIDATION_PREREQUISITE: Patience = Patience {
    watchdog: seeddesk_core::clock::Watchdog::named("merge_manager.validation_prerequisite"),
    budget: VALIDATION_PREREQUISITE_TIMEOUT,
};

pub(super) fn run_bounded_command(
    command: &mut Command,
    timeout: Duration,
    output_limit: usize,
    label: &str,
) -> Result<RawCommandOutput> {
    run_bounded_command_with_input(command, None, timeout, output_limit, label)
}

/// The same bounded run, with `input` written to the child's standard input,
/// which is then closed. A child that exits or is killed before reading all of
/// it simply ends the write; what the child did is still what it printed.
pub(super) fn run_bounded_command_with_input(
    command: &mut Command,
    input: Option<Vec<u8>>,
    timeout: Duration,
    output_limit: usize,
    label: &str,
) -> Result<RawCommandOutput> {
    let administration = worktree_administration_for_command(command)?;
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    if input.is_some() {
        command.stdin(Stdio::piped());
    }
    let leases = administration.iter().collect::<Vec<_>>();
    let mut child = spawn_auxiliary_with_descriptors(
        command,
        seeddesk_core::lock_diagnostics::AuxiliaryDescriptors::leases(&leases),
        label,
    )?;
    let writer = match input {
        Some(input) => {
            let mut stdin = child
                .stdin
                .take()
                .ok_or_else(|| anyhow!("{label} stdin pipe is missing"))?;
            Some(thread::spawn(move || {
                let _ = stdin.write_all(&input);
            }))
        }
        None => None,
    };
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("{label} stdout pipe is missing"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| anyhow!("{label} stderr pipe is missing"))?;
    let capture_limit = output_limit.saturating_add(1);
    let stdout_reader = bounded_capture_reader(stdout, capture_limit);
    let stderr_reader = bounded_capture_reader(stderr, capture_limit);
    let Some(status) = seeddesk_wait::child_exit(&mut child, &BOUNDED_COMMAND.within(timeout))?
    else {
        let process_group =
            i32::try_from(child.id()).with_context(|| format!("{label} PID does not fit pid_t"))?;
        if unsafe { libc::kill(-process_group, libc::SIGKILL) } != 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                return Err(error).with_context(|| format!("kill timed-out {label}"));
            }
        }
        let _ = child.wait();
        if let Some(writer) = writer {
            let _ = writer.join();
        }
        bail!("{label} timed out after {} seconds", timeout.as_secs());
    };
    if let Some(writer) = writer {
        writer
            .join()
            .map_err(|_| anyhow!("{label} stdin writer panicked"))?;
    }
    let stdout = stdout_reader
        .join()
        .map_err(|_| anyhow!("{label} stdout reader panicked"))??;
    let stderr = stderr_reader
        .join()
        .map_err(|_| anyhow!("{label} stderr reader panicked"))??;
    if stdout.len() > output_limit || stderr.len() > output_limit {
        return Err(CommandOutputLimitExceeded {
            label: label.to_owned(),
            limit: output_limit,
        }
        .into());
    }
    Ok(RawCommandOutput {
        status,
        stdout,
        stderr,
    })
}

pub(super) fn bounded_capture_reader(
    mut reader: impl Read + Send + 'static,
    limit: usize,
) -> thread::JoinHandle<Result<Vec<u8>>> {
    thread::spawn(move || {
        let mut captured = Vec::new();
        let mut buffer = [0_u8; 8192];
        loop {
            let count = reader.read(&mut buffer)?;
            if count == 0 {
                return Ok(captured);
            }
            let remaining = limit.saturating_sub(captured.len());
            captured.extend_from_slice(&buffer[..count.min(remaining)]);
        }
    })
}

pub(super) fn join_capture_reader(
    reader: thread::JoinHandle<Result<Vec<u8>>>,
    label: &str,
    stream: &str,
) -> Result<Vec<u8>> {
    reader
        .join()
        .map_err(|_| anyhow!("{label} {stream} reader panicked"))?
}

pub(super) fn terminate_child_process_group(
    child: &mut std::process::Child,
    label: &str,
) -> Result<()> {
    if child.try_wait()?.is_some() {
        return Ok(());
    }
    let process_group =
        i32::try_from(child.id()).with_context(|| format!("{label} PID does not fit pid_t"))?;
    if unsafe { libc::kill(-process_group, libc::SIGKILL) } != 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::ESRCH) {
            child.kill().with_context(|| {
                format!("terminate {label} after process-group kill failed: {error}")
            })?;
        }
    }
    child
        .wait()
        .with_context(|| format!("reap terminated {label}"))?;
    Ok(())
}

/// Supervises a child until exit, manager stop, timeout, or user stop; stoppable is set only for
/// the exact stoppable gate run (None for probes, repair agents, and Git) so gate stop requests
/// cannot kill unrelated children.
pub(super) fn wait_for_child(
    shared: &Shared,
    child: &mut std::process::Child,
    patience: Patience,
    label: &str,
    stoppable: Option<&ValidationRun>,
) -> Result<SupervisedExit> {
    wait_for_child_deadline(shared, child, Some(patience), label, stoppable)
}

pub(super) fn wait_for_child_deadline(
    shared: &Shared,
    child: &mut std::process::Child,
    patience: Option<Patience>,
    label: &str,
    stoppable: Option<&ValidationRun>,
) -> Result<SupervisedExit> {
    wait_for_child_until(shared, child, patience, label, |shared| match stoppable {
        Some(run) => shared.validation_stop_requested(run),
        None => Ok(false),
    })
}

/// Supervise `child` until it exits, the manager stops, its `patience` runs
/// out, or `stop_requested` says a person asked for this exact run to end.
/// The process group is killed in every case but the first.
pub(super) fn wait_for_child_until(
    shared: &Shared,
    child: &mut std::process::Child,
    patience: Option<Patience>,
    label: &str,
    stop_requested: impl Fn(&Shared) -> Result<bool>,
) -> Result<SupervisedExit> {
    let deadline = patience.map(|patience| patience.watchdog.within(patience.budget));
    // Subscribe before checking state so a concurrent stop request still wakes the wait.
    let woken = shared.supervision.subscribe()?;
    let process = seeddesk_wait::Process::of_child(child)
        .with_context(|| format!("watch {label} for its exit"))?;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(SupervisedExit {
                status,
                timed_out: false,
                shutdown: false,
                cancelled: false,
            });
        }
        let shutdown = shared.is_shutdown()?;
        let timed_out = deadline
            .as_ref()
            .is_some_and(|deadline| seeddesk_wait::Bound::remaining(deadline).is_none());
        let cancelled = stop_requested(shared)?;
        if shutdown || timed_out || cancelled {
            let process_group = i32::try_from(child.id())
                .with_context(|| format!("{label} PID does not fit pid_t"))?;
            if unsafe { libc::kill(-process_group, libc::SIGKILL) } != 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::ESRCH) {
                    return Err(error).with_context(|| format!("kill timed-out {label}"));
                }
            }
            let status = child.wait()?;
            return Ok(SupervisedExit {
                status,
                timed_out,
                shutdown,
                // Shutdown outranks user cancellation so durable state stays crash-recoverable.
                cancelled: cancelled && !shutdown,
            });
        }
        let watched = [
            (process.as_fd(), seeddesk_wait::Interest::Readable),
            (woken.as_fd(), seeddesk_wait::Interest::Readable),
        ];
        match &deadline {
            Some(deadline) => seeddesk_wait::first_ready(&watched, deadline)?,
            None => seeddesk_wait::first_ready(&watched, &seeddesk_wait::Forever)?,
        };
        woken.clear()?;
    }
}

/// Spawns command writing raw output to the bounded log at output_path and optionally streaming
/// live lines to activity; activity reading/filtering never alters the log used to classify runs.
pub(super) fn spawn_with_observed_log(
    command: &mut Command,
    output_path: &Path,
    activity: Option<&ChildActivity>,
    host_unusable: Option<Arc<Mutex<Option<String>>>>,
) -> Result<(std::process::Child, Vec<thread::JoinHandle<Result<()>>>)> {
    #[allow(clippy::disallowed_methods)]
    // host-open: O_CREAT | O_EXCL makes a new file and never opens one put there, so it cannot wait
    let file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(output_path)
        .with_context(|| format!("create bounded child log {}", output_path.display()))?;
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("child stdout pipe is missing"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| anyhow!("child stderr pipe is missing"))?;
    let log = Arc::new(Mutex::new(BoundedChildLog {
        file,
        written: 0,
        truncated: false,
    }));
    let readers: Vec<Box<dyn Read + Send>> = vec![Box::new(stdout), Box::new(stderr)];
    let mut handles = Vec::new();
    for mut reader in readers {
        let host_unusable = host_unusable.clone();
        let thread_log = Arc::clone(&log);
        let mut lines =
            activity.map(|activity| ActivityLineReader::new(activity.publisher.clone()));
        handles.push(thread::spawn(move || {
            let mut buffer = [0_u8; 8192];
            let mut host_condition =
                seeddesk_workflow::gate_checkpoint::HostConditionOutput::default();
            let mut write_error = None;
            loop {
                let count = reader.read(&mut buffer)?;
                if count == 0 {
                    host_condition.finish();
                    if let Some(condition) = &host_condition.condition {
                        if let Some(report) = &host_unusable {
                            *report
                                .lock()
                                .map_err(|_| anyhow!("host condition lock was poisoned"))? =
                                Some(condition.clone());
                        }
                    }
                    if let Some(lines) = lines.as_mut() {
                        lines.flush();
                    }
                    return write_error.map_or(Ok(()), Err);
                }
                host_condition.observe(&buffer[..count]);
                if let Some(condition) = &host_condition.condition {
                    if let Some(report) = &host_unusable {
                        *report
                            .lock()
                            .map_err(|_| anyhow!("host condition lock was poisoned"))? =
                            Some(condition.clone());
                    }
                }
                {
                    let mut log = thread_log
                        .lock()
                        .map_err(|_| anyhow!("bounded child log lock was poisoned"))?;
                    if write_error.is_none() {
                        if let Err(error) = log.write_chunk(&buffer[..count]) {
                            write_error = Some(error);
                        }
                    }
                }
                if let Some(lines) = lines.as_mut() {
                    lines.push(&buffer[..count]);
                }
            }
        }));
    }
    Ok((child, handles))
}

impl BoundedChildLog {
    pub(super) fn write_chunk(&mut self, bytes: &[u8]) -> Result<()> {
        let payload_limit = MAX_CHILD_LOG_BYTES.saturating_sub(CHILD_LOG_TRUNCATION_MARKER.len());
        let available = payload_limit.saturating_sub(self.written);
        let count = available.min(bytes.len());
        if count > 0 {
            self.file.write_all(&bytes[..count])?;
            self.written = self.written.saturating_add(count);
        }
        if count < bytes.len() && !self.truncated {
            self.file.write_all(CHILD_LOG_TRUNCATION_MARKER)?;
            self.file.flush()?;
            self.truncated = true;
        }
        Ok(())
    }
}

pub(super) fn append_diagnostic_log(path: &Path, message: &str) -> Result<()> {
    #[allow(clippy::disallowed_methods)]
    // host-open: the manager's own logs, which every sandbox hides
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("open diagnostic log {}", path.display()))?;
    // A person's reading, not recovery state: not synced.
    writeln!(file, "{message}")?;
    Ok(())
}

pub(super) fn write_diagnostic_snapshot(path: &Path, message: &str) -> Result<()> {
    #[allow(clippy::disallowed_methods)]
    // host-open: the manager's own logs, which every sandbox hides
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("open diagnostic snapshot {}", path.display()))?;
    writeln!(file, "{}", bounded(message))?;
    Ok(())
}

pub(super) fn worktree_administration_for_command(
    command: &Command,
) -> Result<Option<seeddesk_core::lock_diagnostics::HeldFlock>> {
    let Some(repository) =
        seeddesk_core::lock_diagnostics::git_worktree_administration_repository(command)
    else {
        return Ok(None);
    };
    let common = git_stdout(
        &repository,
        ["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    Ok(Some(
        seeddesk_core::lock_diagnostics::git_worktree_administration_lock(Path::new(&common))?,
    ))
}
/// The same typed lease route as Mutator's auxiliary-command spawn. The
/// parent holds each guard and the child handle owns its share until reaped.
#[allow(clippy::disallowed_methods)]
pub(super) fn spawn_auxiliary_with_descriptors(
    command: &mut Command,
    descriptors: seeddesk_core::lock_diagnostics::AuxiliaryDescriptors<'_>,
    label: &str,
) -> Result<LeasedAdministrationChild> {
    ensure!(
        descriptors.opened.is_empty(),
        "this Git spawn carries lock leases only"
    );
    let (inherited, shares): (Vec<_>, Vec<_>) = descriptors
        .leases
        .iter()
        .map(|held| {
            let file = held.file().try_clone()?;
            let (_, share) = held.share_with_child();
            Ok((file, share))
        })
        .collect::<io::Result<Vec<_>>>()?
        .into_iter()
        .unzip();
    // SAFETY: only async-signal-safe fcntl calls run after fork; all storage
    // and lease shares were prepared in the parent. The command inherits the
    // descriptors while its parent retains their guards until reaping. The
    // closure owns duplicates so reusing the Command never refers to closed
    // descriptors; the guard's explicit unlock ends every retained duplicate.
    unsafe {
        command.pre_exec(move || {
            for file in &inherited {
                let descriptor = std::os::fd::AsRawFd::as_raw_fd(file);
                let flags = libc::fcntl(descriptor, libc::F_GETFD);
                if flags == -1
                    || libc::fcntl(descriptor, libc::F_SETFD, flags & !libc::FD_CLOEXEC) == -1
                {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    let child = command.spawn().with_context(|| format!("launch {label}"))?;
    Ok(LeasedAdministrationChild {
        child,
        _shares: shares,
    })
}

/// Drop the child before its retained administration guard on every error
/// path, so a timeout or failed observation never unlocks live Git work.
pub(super) struct LeasedAdministrationChild {
    child: std::process::Child,
    _shares: Vec<seeddesk_core::lock_diagnostics::ChildShare>,
}
impl std::ops::Deref for LeasedAdministrationChild {
    type Target = std::process::Child;
    fn deref(&self) -> &std::process::Child {
        &self.child
    }
}
impl std::ops::DerefMut for LeasedAdministrationChild {
    fn deref_mut(&mut self) -> &mut std::process::Child {
        &mut self.child
    }
}
impl Drop for LeasedAdministrationChild {
    fn drop(&mut self) {
        let _ = terminate_child_process_group(&mut self.child, "worktree administration child");
    }
}
