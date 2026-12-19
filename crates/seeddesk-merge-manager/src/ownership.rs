use super::*;

/// Waits for a terminated owner's singleton lock to be released by the kernel.
const OWNER_RECOVERY_LOCK: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("merge_manager.owner_recovery_lock");

/// Identity written into the repository-wide singleton lock while it is held.
/// The process start tick and executable inode pair make a recycled PID
/// distinguishable from the daemon that acquired the lock.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct ManagerOwnerIdentity {
    pub(super) schema: u32,
    pub(super) uid: u32,
    pub(super) pid: u32,
    pub(super) process_group_id: i32,
    pub(super) start_ticks: u64,
    pub(super) executable_device: u64,
    pub(super) executable_inode: u64,
    pub(super) socket_path: PathBuf,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum OwnerStatusResponse {
    Free {
        schema: u32,
    },
    Owned {
        schema: u32,
        owner: ManagerOwnerIdentity,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum OwnerRecoveryResponse {
    Recovered {
        schema: u32,
        pid: u32,
    },
    NoOwner {
        schema: u32,
    },
    Responsive {
        schema: u32,
        owner: ManagerOwnerIdentity,
    },
    Refused {
        schema: u32,
        reason: String,
    },
}

pub(super) fn lock_instance(path: &Path, socket_path: &Path) -> Result<HeldFlock> {
    lock_instance_with_publisher(path, socket_path, publish_owner_identity)
}

pub(super) fn lock_instance_with_publisher(
    path: &Path,
    socket_path: &Path,
    publish: impl FnOnce(&mut File, &ManagerOwnerIdentity) -> Result<()>,
) -> Result<HeldFlock> {
    // Acquire this before the lifetime lock: a probe must not observe the
    // new owner until its identity is complete, including on the first start.
    let _record_guard = lock_owner_record(path)?;
    let file = open_instance_lock(path)?;
    let lock =
        match try_acquire_instance_lock(file, CrossProcessLockPurpose::MergeManagerSingleton)? {
            Ok(lock) => lock,
            Err(mut file) => {
                let owner = read_owner_identity(&mut file).ok();
                bail!(
                    "another merge manager owns this repository; connect to {}",
                    owner
                        .as_ref()
                        .map_or(socket_path, |identity| identity.socket_path.as_path())
                        .display()
                );
            }
        };
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .with_context(|| format!("restrict singleton lock {}", path.display()))?;
    let identity = process_identity(std::process::id(), socket_path)?;
    let mut file = lock.file().try_clone()?;
    publish(&mut file, &identity)?;
    let context = LockAcquisitionContext::capture(
        CrossProcessLockPurpose::MergeManagerSingleton,
        LockMode::Exclusive,
        LockProvenance::ExclusiveAcquisition,
    )
    .context("capture merge-manager singleton acquisition")?;
    eprintln!(
        "merge_manager_lock_acquired context={}",
        serde_json::to_string(&context).context("encode merge-manager lock acquisition")?
    );
    Ok(lock)
}

pub(super) fn publish_owner_identity(
    file: &mut File,
    identity: &ManagerOwnerIdentity,
) -> Result<()> {
    // Replacing this file by rename would replace the inode whose lock
    // excludes other daemons. Its separate record guard protects this rewrite.
    file.set_len(0)?;
    file.rewind()?;
    serde_json::to_writer(&mut *file, identity).context("encode singleton owner identity")?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    Ok(())
}

pub(super) fn owner_record_lock_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".identity-lock");
    PathBuf::from(name)
}

fn lock_owner_record(path: &Path) -> Result<HeldFlock> {
    let mut file = open_instance_lock(&owner_record_lock_path(path))?;
    loop {
        match HeldFlock::acquire(
            file,
            LockMode::Exclusive,
            false,
            CrossProcessLockPurpose::MergeManagerOwnerRecord,
        )
        .context("protect singleton owner record")?
        {
            Ok(guard) => {
                let _ = seeddesk_core::lock_diagnostics::publish_lock_context(
                    guard.file(),
                    CrossProcessLockPurpose::MergeManagerOwnerRecord,
                    LockMode::Exclusive,
                    LockProvenance::ExclusiveAcquisition,
                );
                return Ok(guard);
            }
            Err((interrupted, LockAttempt::Interrupted)) => file = interrupted,
            Err(_) => bail!("blocking singleton record lock was not acquired"),
        }
    }
}

pub(super) fn open_instance_lock(path: &Path) -> Result<File> {
    #[allow(clippy::disallowed_methods)]
    // host-open: a lock file opened read-write, which never waits on a pipe, and checked by its descriptor next
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(path)
        .with_context(|| format!("open singleton lock {}", path.display()))?;
    let metadata = file
        .metadata()
        .with_context(|| format!("inspect singleton lock {}", path.display()))?;
    let effective_uid = unsafe { libc::geteuid() };
    if !metadata.file_type().is_file() || metadata.uid() != effective_uid {
        bail!(
            "singleton lock {} must be a regular file owned by uid {effective_uid}",
            path.display()
        );
    }
    Ok(file)
}

/// Acquire the singleton lock on this file description, or hand the file back
/// when another description holds it.
pub(super) fn try_acquire_instance_lock(
    file: File,
    purpose: CrossProcessLockPurpose,
) -> Result<std::result::Result<HeldFlock, File>> {
    match HeldFlock::acquire(file, LockMode::Exclusive, true, purpose)
        .context("probe singleton lock")?
    {
        Ok(lock) => Ok(Ok(lock)),
        Err((_, LockAttempt::Interrupted)) => {
            Err(io::Error::from(io::ErrorKind::Interrupted)).context("probe singleton lock")
        }
        Err((file, _contended)) => Ok(Err(file)),
    }
}

pub(super) fn unlock_instance(probe: HeldFlock) -> Result<()> {
    probe.release().context("release singleton lock probe")
}

pub(super) fn read_owner_identity(file: &mut File) -> Result<ManagerOwnerIdentity> {
    file.rewind()?;
    let mut bytes = Vec::new();
    file.take(OWNER_RECORD_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .context("read singleton owner identity")?;
    if u64::try_from(bytes.len())? > OWNER_RECORD_MAX_BYTES {
        bail!("singleton owner identity exceeds its size limit");
    }
    let identity: ManagerOwnerIdentity =
        serde_json::from_slice(&bytes).context("decode singleton owner identity")?;
    validate_owner_record(&identity)?;
    Ok(identity)
}

pub(super) fn validate_owner_record(identity: &ManagerOwnerIdentity) -> Result<()> {
    if identity.schema != OWNER_RECORD_SCHEMA {
        bail!(
            "unsupported singleton owner schema {} (expected {OWNER_RECORD_SCHEMA})",
            identity.schema
        );
    }
    if identity.pid == 0 || identity.process_group_id <= 0 {
        bail!("singleton owner contains an invalid process identity");
    }
    if !identity.socket_path.is_absolute() {
        bail!("singleton owner contains a non-absolute socket path");
    }
    Ok(())
}

pub(super) fn process_identity(pid: u32, socket_path: &Path) -> Result<ManagerOwnerIdentity> {
    let process_directory = PathBuf::from(format!("/proc/{pid}"));
    let process_metadata =
        fs::metadata(&process_directory).with_context(|| format!("inspect process {pid}"))?;
    #[allow(clippy::disallowed_methods)]
    // host-open: procfs, where no sandbox and no tested code can put a pipe or a link
    let stat = fs::read_to_string(process_directory.join("stat"))
        .with_context(|| format!("read process {pid} stat"))?;
    let start_ticks = parse_process_start_ticks(&stat)?;
    let executable_metadata = fs::metadata(process_directory.join("exe"))
        .with_context(|| format!("inspect process {pid} executable"))?;
    let process_group_id = unsafe { libc::getpgid(i32::try_from(pid)?) };
    if process_group_id <= 0 {
        return Err(io::Error::last_os_error())
            .with_context(|| format!("inspect process group for {pid}"));
    }
    Ok(ManagerOwnerIdentity {
        schema: OWNER_RECORD_SCHEMA,
        uid: process_metadata.uid(),
        pid,
        process_group_id,
        start_ticks,
        executable_device: executable_metadata.dev(),
        executable_inode: executable_metadata.ino(),
        socket_path: socket_path.to_path_buf(),
    })
}

pub(super) fn parse_process_start_ticks(stat: &str) -> Result<u64> {
    let after_name = stat
        .rfind(") ")
        .map(|index| &stat[index + 2..])
        .context("process stat is missing its command terminator")?;
    // `after_name` starts at field 3 (state); starttime is field 22.
    after_name
        .split_whitespace()
        .nth(19)
        .context("process stat is missing starttime")?
        .parse()
        .context("process stat starttime is invalid")
}

pub(super) fn inspect_instance_owner(lock_path: &Path) -> Result<OwnerStatusResponse> {
    inspect_instance_owner_with_reader(lock_path, read_owner_identity)
}

pub(super) fn inspect_instance_owner_with_reader(
    lock_path: &Path,
    read: impl FnOnce(&mut File) -> Result<ManagerOwnerIdentity>,
) -> Result<OwnerStatusResponse> {
    let _record_guard = lock_owner_record(lock_path)?;
    let file = open_instance_lock(lock_path)?;
    let mut file =
        match try_acquire_instance_lock(file, CrossProcessLockPurpose::MergeManagerSingletonProbe)?
        {
            Ok(probe) => {
                unlock_instance(probe)?;
                return Ok(OwnerStatusResponse::Free {
                    schema: OWNER_STATUS_SCHEMA,
                });
            }
            Err(file) => file,
        };
    Ok(OwnerStatusResponse::Owned {
        schema: OWNER_STATUS_SCHEMA,
        owner: read(&mut file)?,
    })
}

pub(super) fn owner_matches_live_process(expected: &ManagerOwnerIdentity) -> Result<()> {
    validate_owner_record(expected)?;
    let effective_uid = unsafe { libc::geteuid() };
    if expected.uid != effective_uid {
        bail!(
            "singleton owner uid {} differs from recovery uid {effective_uid}",
            expected.uid
        );
    }
    let observed = process_identity(expected.pid, &expected.socket_path)?;
    if observed != *expected {
        bail!("singleton owner process identity changed");
    }
    Ok(())
}

/// Bounded liveness ping parameterized by `timeout` so loaded-machine tests of response
/// classification can pass a wider budget without widening the short production
/// `OWNER_RECOVERY_PING_TIMEOUT` (0.75 s) liveness deadline.
pub(super) fn bounded_owner_ping_with_timeout(socket_path: &Path, timeout: Duration) -> Result<()> {
    let mut stream = connect_unix_with_timeout(socket_path, timeout)
        .with_context(|| format!("connect to owner socket {}", socket_path.display()))?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    // Drain response even on write EPIPE/ECONNRESET: a saturated daemon may send its capacity
    // sentinel and close before reading Ping.
    let write_result = (|| -> Result<()> {
        serde_json::to_writer(&mut stream, &ManagerRequest::Ping).context("encode owner ping")?;
        stream.write_all(b"\n").context("write owner ping")?;
        stream.flush().context("flush owner ping")?;
        Ok(())
    })();
    let mut line = String::new();
    let read_result = BufReader::new(stream)
        .take(u64::try_from(MAX_MERGE_MANAGER_MESSAGE_BYTES + 1)?)
        .read_line(&mut line);
    let response = if read_result.is_ok()
        && line.len() <= MAX_MERGE_MANAGER_MESSAGE_BYTES
        && line.ends_with('\n')
    {
        serde_json::from_str::<ManagerResponse>(&line).ok()
    } else {
        None
    };
    if matches!(
        response,
        Some(ManagerResponse::Error { ref message })
            if message == MERGE_MANAGER_CAPACITY_ERROR_MESSAGE
    ) {
        return Ok(());
    }
    write_result?;
    read_result.context("read owner ping response")?;
    if line.len() > MAX_MERGE_MANAGER_MESSAGE_BYTES || !line.ends_with('\n') {
        bail!("owner ping returned an invalid bounded response");
    }
    match serde_json::from_str::<ManagerResponse>(&line).context("decode owner ping")? {
        ManagerResponse::Pong {
            protocol_version, ..
        } if protocol_version == MERGE_MANAGER_PROTOCOL_VERSION => Ok(()),
        response => bail!("owner returned {response:?} to bounded ping"),
    }
}

pub(super) fn refused_recovery(reason: impl Into<String>) -> OwnerRecoveryResponse {
    OwnerRecoveryResponse::Refused {
        schema: OWNER_STATUS_SCHEMA,
        reason: reason.into(),
    }
}

pub(super) fn recover_unresponsive_owner(
    lock_path: &Path,
    expected: &ManagerOwnerIdentity,
) -> Result<OwnerRecoveryResponse> {
    recover_unresponsive_owner_with_ping_timeout(lock_path, expected, OWNER_RECOVERY_PING_TIMEOUT)
}

/// [`recover_unresponsive_owner`] with the liveness ping's budget handed in;
/// see [`bounded_owner_ping_with_timeout`] for why a test may widen it.
pub(super) fn recover_unresponsive_owner_with_ping_timeout(
    lock_path: &Path,
    expected: &ManagerOwnerIdentity,
    ping_timeout: Duration,
) -> Result<OwnerRecoveryResponse> {
    recover_unresponsive_owner_with_pidfd(lock_path, expected, ping_timeout, open_pidfd)
}

pub(super) fn recover_unresponsive_owner_with_pidfd(
    lock_path: &Path,
    expected: &ManagerOwnerIdentity,
    ping_timeout: Duration,
    open_pidfd: impl FnOnce(u32) -> io::Result<File>,
) -> Result<OwnerRecoveryResponse> {
    validate_owner_record(expected)?;
    let _record_guard = lock_owner_record(lock_path)?;
    let file = open_instance_lock(lock_path)?;
    let mut file =
        match try_acquire_instance_lock(file, CrossProcessLockPurpose::MergeManagerSingletonProbe)?
        {
            Ok(probe) => {
                unlock_instance(probe)?;
                return Ok(OwnerRecoveryResponse::NoOwner {
                    schema: OWNER_STATUS_SCHEMA,
                });
            }
            Err(file) => file,
        };
    let recorded = read_owner_identity(&mut file)?;
    if recorded != *expected {
        return Ok(refused_recovery("singleton owner record changed"));
    }
    if let Err(error) = owner_matches_live_process(expected) {
        return Ok(refused_recovery(format!(
            "owner identity mismatch: {error:#}"
        )));
    }
    if bounded_owner_ping_with_timeout(&expected.socket_path, ping_timeout).is_ok() {
        return Ok(OwnerRecoveryResponse::Responsive {
            schema: OWNER_STATUS_SCHEMA,
            owner: expected.clone(),
        });
    }

    // Recheck lock, durable record, live process identity, and socket just before opening a pidfd
    // so a released lock, restarted daemon, recycled PID, or recovered socket safely aborts instead
    // of signalling a raced process.
    file =
        match try_acquire_instance_lock(file, CrossProcessLockPurpose::MergeManagerSingletonProbe)?
        {
            Ok(probe) => {
                unlock_instance(probe)?;
                return Ok(OwnerRecoveryResponse::NoOwner {
                    schema: OWNER_STATUS_SCHEMA,
                });
            }
            Err(file) => file,
        };
    if read_owner_identity(&mut file)? != *expected {
        return Ok(refused_recovery("singleton owner changed during recovery"));
    }
    if let Err(error) = owner_matches_live_process(expected) {
        return Ok(refused_recovery(format!(
            "owner identity changed during recovery: {error:#}"
        )));
    }
    if bounded_owner_ping_with_timeout(&expected.socket_path, ping_timeout).is_ok() {
        return Ok(OwnerRecoveryResponse::Responsive {
            schema: OWNER_STATUS_SCHEMA,
            owner: expected.clone(),
        });
    }

    if expected.pid == std::process::id() {
        return Ok(refused_recovery(
            "a process cannot recover its own singleton lock",
        ));
    }
    let pidfd = open_pidfd(expected.pid).map_err(anyhow::Error::from)?;
    file =
        match try_acquire_instance_lock(file, CrossProcessLockPurpose::MergeManagerSingletonProbe)?
        {
            Ok(probe) => {
                unlock_instance(probe)?;
                return Ok(OwnerRecoveryResponse::NoOwner {
                    schema: OWNER_STATUS_SCHEMA,
                });
            }
            Err(file) => file,
        };
    if read_owner_identity(&mut file)? != *expected {
        return Ok(refused_recovery(
            "singleton owner changed immediately before signal",
        ));
    }
    if let Err(error) = owner_matches_live_process(expected) {
        return Ok(refused_recovery(format!(
            "owner identity changed before signal: {error:#}"
        )));
    }
    if bounded_owner_ping_with_timeout(&expected.socket_path, ping_timeout).is_ok() {
        return Ok(OwnerRecoveryResponse::Responsive {
            schema: OWNER_STATUS_SCHEMA,
            owner: expected.clone(),
        });
    }
    if let Err(error) = pidfd_send_signal(&pidfd, libc::SIGSTOP) {
        return Ok(refused_recovery(format!(
            "could not pin unresponsive owner before termination: {error}"
        )));
    }
    // Only kill the process group when daemon leads its own group so a user's shell group is never
    // killed.
    if expected.process_group_id == i32::try_from(expected.pid)? {
        unsafe {
            libc::kill(-expected.process_group_id, libc::SIGKILL);
        }
    }
    if let Err(error) = pidfd_send_signal(&pidfd, libc::SIGKILL) {
        if error.raw_os_error() != Some(libc::ESRCH) {
            let _ = pidfd_send_signal(&pidfd, libc::SIGCONT);
            return Err(error).context("terminate verified unresponsive owner");
        }
    }

    let deadline = OWNER_RECOVERY_LOCK.within(OWNER_RECOVERY_LOCK_TIMEOUT);
    let mut expired = false;
    loop {
        file = match try_acquire_instance_lock(
            file,
            CrossProcessLockPurpose::MergeManagerSingletonProbe,
        )? {
            Ok(probe) => {
                unlock_instance(probe)?;
                return Ok(OwnerRecoveryResponse::Recovered {
                    schema: OWNER_STATUS_SCHEMA,
                    pid: expected.pid,
                });
            }
            Err(file) => file,
        };
        if read_owner_identity(&mut file).is_ok_and(|owner| owner != *expected) {
            return Ok(OwnerRecoveryResponse::Recovered {
                schema: OWNER_STATUS_SCHEMA,
                pid: expected.pid,
            });
        }
        if expired {
            bail!(
                "verified owner {} was terminated but singleton lock did not release",
                expected.pid
            );
        }
        // Wait on flock release rather than leader exit alone because child processes may inherit
        // the lock fd.
        expired = !seeddesk_wait::lock_free(lock_path, &deadline)
            .context("wait for the singleton lock's release")?;
    }
}

pub(super) fn open_pidfd(pid: u32) -> io::Result<File> {
    let descriptor = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    if descriptor < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { File::from_raw_fd(i32::try_from(descriptor).expect("pidfd fits in i32")) })
    }
}

pub(super) fn pidfd_send_signal(pidfd: &File, signal: i32) -> io::Result<()> {
    let result = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            pidfd.as_raw_fd(),
            signal,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        )
    };
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Remove legacy top-level socket under singleton lock; its presence causes sandboxes to hide the
/// state dir.
pub(super) fn retire_socket_among_records(paths: &ManagerPaths) -> Result<()> {
    let path = paths.state_directory.join(SOCKET_FILE_NAME);
    if path == paths.socket_path {
        return Ok(());
    }
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_socket() => fs::remove_file(&path)
            .with_context(|| format!("remove older manager socket {}", path.display())),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => {
            Err(error).with_context(|| format!("inspect older socket path {}", path.display()))
        }
    }
}

pub(super) fn prepare_socket_path(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_socket() => fs::remove_file(path)
            .with_context(|| format!("remove stale manager socket {}", path.display())),
        Ok(_) => bail!(
            "refusing to replace non-socket manager path {}",
            path.display()
        ),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("inspect socket path {}", path.display())),
    }
}
