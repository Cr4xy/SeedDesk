use super::*;
use crate::{
    published_lock_context_detail, report_lock_contention, validate_chat_identity,
    validate_host_descriptor, AtomicI32, GuardianHostedChatDescriptor,
    SHARED_CHAT_OWNER_LOCK_SUFFIX, SHARED_CHAT_PROCESS_LOCK_SUFFIX,
    SHARED_CHAT_WORKSPACE_LOCK_SUFFIX,
};
use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::lock_diagnostics::{
    clear_lock_provenance_at, publish_lock_context, publish_lock_provenance_at, read_lock_context,
    CrossProcessLockPurpose, HeldFlock, InheritedFlock, LockAttempt, LockMode, LockProvenance,
    LOCK_PROVENANCE_WARNING_RECORDS, MAX_LOCK_PROVENANCE_RECORDS,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io,
    os::{
        fd::AsRawFd,
        unix::fs::{FileExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    sync::atomic::Ordering,
    time::Duration,
};

/// The sidecar file naming the window that currently runs a chat's agent.
/// Unlike the log's identity line, which records the window that created the
/// chat, this one is replaced whenever a window resumes the chat.
pub const CHAT_OWNER_SUFFIX: &str = ".owner";
/// The file whose exclusive `flock` a window holds for exactly as long as it
/// runs a chat's agent. The kernel releases it when that process dies, which
/// is what makes a dead owner's chat safely resumable.
pub const CHAT_OWNER_LOCK_SUFFIX: &str = SHARED_CHAT_OWNER_LOCK_SUFFIX;
pub const CHAT_PROCESS_LOCK_SUFFIX: &str = SHARED_CHAT_PROCESS_LOCK_SUFFIX;
/// Inherited by auxiliary Bubblewrap subprocesses so a replacement host waits until crashed
/// subprocesses exit.
pub static CHAT_HOST_PROCESS_LEASE_FD: AtomicI32 = AtomicI32::new(-1);
/// The per-chat lock serializing archive-marker changes with removal of that
/// chat's linked checkout. A restore may race a cleanup eligibility check, but
/// it can never race the deletion itself or leave an unarchived chat removed.
pub const CHAT_WORKSPACE_LOCK_SUFFIX: &str = SHARED_CHAT_WORKSPACE_LOCK_SUFFIX;
/// 10s budget (1000 x 10ms) covers durable writes under full acceptance load without freezing
/// foreground ops on slow deletions (`lifecycle_claim_waits_for` never waits on removals).
/// Every claim releases with `LOCK_UN` so forked children inheriting fds never hold the lock.
pub const CHAT_LOCK_CLAIM_ATTEMPTS: u32 = 1_000;
pub const CHAT_LOCK_CLAIM_RETRY: Duration = Duration::from_millis(10);

const CHAT_LOCK_CLAIM: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.workspace_lifecycle_claim");

/// Notified whenever a claim starts waiting out another write, so a test can
/// let that write go at exactly that moment.
#[cfg(any(test, feature = "test-support"))]
pub static CHAT_LOCK_CLAIM_WAITING: seeddesk_wait::Signal = seeddesk_wait::Signal::new();

/// 5s wait for already-killed crashed-host processes to finish kernel exit teardown under load.
/// Short enough that a stuck-in-kernel process won't block the guardian's other chats (the window
/// retries on its own).
pub const CHAT_PROCESS_EXIT_PATIENCE: Duration = Duration::from_secs(5);

const CHAT_PROCESS_EXIT: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.chat_process_exit");

/// Notified whenever a rebuilt host starts waiting for its predecessor's
/// processes, so a test can let them exit at exactly that moment.
#[cfg(any(test, feature = "test-support"))]
pub static CHAT_PROCESS_EXIT_WAITING: seeddesk_wait::Signal = seeddesk_wait::Signal::new();

/// Writes wait for other writes; removals wait for nothing (defer to next reconciliation), and
/// nothing waits for removals (other writes fail fast).
/// Archive changes leave a request via `ChatStore::write_chat_archived` that readers honor
/// immediately and cleanup applies before unlock, so Archive/Restore never blocks on deletion.
pub fn lifecycle_claim_waits_for(
    requested: CrossProcessLockPurpose,
    holder: Option<CrossProcessLockPurpose>,
) -> bool {
    !matches!(
        (requested, holder),
        (CrossProcessLockPurpose::WorkspaceRemoval, _)
            | (_, Some(CrossProcessLockPurpose::WorkspaceRemoval))
            | (
                CrossProcessLockPurpose::WorkspaceArchiveChange,
                Some(CrossProcessLockPurpose::MutatorWorkspaceCleanup),
            )
    )
}

/// The isolated host that owns a chat right now. It normally runs the chat's
/// provider, but may instead hold only a dormant build offer. This mutable
/// state is atomically replaced by whichever host took the chat up.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatOwnerRecord {
    pub schema: u32,
    pub host: GuardianHostedChatDescriptor,
    /// False is written before a normal host releases its flock.
    pub active: bool,
    /// Recorded before stopping the provider so a crash-rebuilt host replays the stop UUID without
    /// stopping a later incarnation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_stop: Option<DurableHostStop>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DurableHostStop {
    pub request_id: String,
    pub fingerprint: [u8; 32],
    /// True for user wire Stop; guardian retirement sets false so it does not cancel a pending
    /// frontend handover.
    pub explicit: bool,
    /// Preserves the last user Stop causal marker across guardian retirements so slower frontends
    /// still observe it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_explicit_request_id: Option<String>,
}

impl DurableHostStop {
    pub fn explicit_request_id(&self) -> Option<&str> {
        if self.explicit {
            Some(self.request_id.as_str())
        } else {
            self.last_explicit_request_id.as_deref()
        }
    }
}

pub fn validate_chat_owner_record(
    record: ChatOwnerRecord,
    expected_identity: &str,
) -> Result<ChatOwnerRecord> {
    ensure!(
        record.schema == CHAT_SIDECAR_SCHEMA,
        "chat owner record schema {} is unsupported",
        record.schema
    );
    validate_host_descriptor(record.host.clone(), expected_identity)?;
    if let Some(stop) = &record.last_stop {
        ensure!(
            uuid::Uuid::try_parse(&stop.request_id)
                .is_ok_and(|uuid| uuid.hyphenated().to_string() == stop.request_id),
            "chat owner record names a non-canonical stop request UUID"
        );
        ensure!(
            stop.last_explicit_request_id
                .as_deref()
                .is_none_or(|request_id| {
                    uuid::Uuid::try_parse(request_id)
                        .is_ok_and(|uuid| uuid.hyphenated().to_string() == request_id)
                }),
            "chat owner record names a non-canonical explicit-stop request UUID"
        );
    }
    Ok(record)
}

/// Publishes advisory provenance for a shared chat-process lock; the kernel flock alone enforces
/// exclusion.
/// If the provenance set is full, logs to the journal and succeeds anyway rather than blocking the
/// provider or build.
fn publish_chat_process_provenance(path: &Path, purpose: CrossProcessLockPurpose) -> Result<()> {
    let started = seeddesk_core::clock::behaviour();
    let crowded = |outcome: &str, records: usize| {
        let _ = crate::diagnostic_line(format!(
            "mutator_lock_provenance_crowded elapsed_ms={} outcome={outcome} records={records} limit={MAX_LOCK_PROVENANCE_RECORDS} purpose={}\n",
            seeddesk_core::clock::behaviour_since(started).as_millis(),
            purpose.as_str(),
        ));
    };
    match publish_lock_provenance_at(
        path,
        purpose,
        LockMode::Shared,
        LockProvenance::ForkInheritedProcessTreeOrigin,
    ) {
        Ok(publication) => {
            if publication.records >= LOCK_PROVENANCE_WARNING_RECORDS {
                crowded("nearly_full", publication.records);
            }
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::StorageFull => {
            crowded("full", MAX_LOCK_PROVENANCE_RECORDS);
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}

/// Exclusive `flock` preventing two hosts from driving the same provider session and transcript
/// concurrently.
/// Kernel releases on process death (no stale-lock repair) and unlocks on drop so concurrently
/// forked children never inherit it.
#[derive(Debug)]
pub struct ChatOwnerClaim {
    _lock: HeldFlock,
}

/// Inherited shared `flock` handed to external process trees (providers, brokered builds) touching
/// a chat's worktree.
/// Ends only when every fd closes, blocking a replacement host's exclusive probe until all
/// crashed-incarnation trees exit.
#[derive(Debug)]
pub struct ChatProcessLease {
    pub file: InheritedFlock,
    path: PathBuf,
}

/// Exclusive side of a chat's process fence proving no process tree holds presence.
/// Non-inherited (`HeldFlock` unlocks on drop); a one-chat host converts it into an inherited lease
/// via `ChatHostProcessLease::install`.
#[derive(Debug)]
pub struct ChatProcessExclusion {
    pub file: HeldFlock,
    path: PathBuf,
}

/// Process-wide fence for a one-chat host: starts exclusive while recovery validates and attaches
/// the worktree, then atomically downgrades to shared presence inherited by auxiliary sandboxes
/// before starting providers or builds.
#[derive(Debug)]
pub struct ChatHostProcessLease {
    lease: ChatProcessLease,
}

impl ChatHostProcessLease {
    pub fn install(exclusion: ChatProcessExclusion) -> Result<Self> {
        let lease = ChatProcessLease {
            file: exclusion.file.into_inherited(),
            path: exclusion.path,
        };
        let descriptor = lease.file.as_raw_fd();
        ensure!(
            CHAT_HOST_PROCESS_LEASE_FD
                .compare_exchange(-1, descriptor, Ordering::AcqRel, Ordering::Acquire)
                .is_ok(),
            "this process already has a chat-host worktree lease"
        );
        Ok(Self { lease })
    }

    pub fn downgrade_to_presence(&self) -> Result<()> {
        let purpose = CrossProcessLockPurpose::ChatProcessPresenceDowngrade;
        match self
            .lease
            .file
            .convert(LockMode::Shared, purpose)
            .context("downgrade chat-host worktree fence to shared presence")?
        {
            LockAttempt::Acquired => {
                publish_chat_process_provenance(&self.lease.path, purpose)
                    .context("publish chat-host worktree presence provenance")?;
            }
            LockAttempt::Interrupted => {
                return Err(io::Error::from(io::ErrorKind::Interrupted))
                    .context("downgrade chat-host worktree fence to shared presence")
            }
            LockAttempt::Contended => unreachable!("blocking flock reported contention"),
        }
        Ok(())
    }
}

impl Drop for ChatHostProcessLease {
    fn drop(&mut self) {
        let descriptor = self.lease.file.as_raw_fd();
        let _ = CHAT_HOST_PROCESS_LEASE_FD.compare_exchange(
            descriptor,
            -1,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }
}

pub struct ChatQuiescenceClaim {
    _owner: ChatOwnerClaim,
    pub _processes: ChatProcessExclusion,
}

#[derive(Debug)]
pub struct WorkspaceLifecycleClaim {
    pub file: HeldFlock,
}

/// Host's worktree ownership handle across agent-process lifetimes: pairs the `ChatStore` with the
/// exclusive `ChatOwnerClaim` passed to whichever process runs next.
#[derive(Debug)]
pub struct ChatOwnership {
    pub store: ChatStore,
    pub _claim: ChatOwnerClaim,
}

impl ChatStore {
    pub fn owner_lock_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_OWNER_LOCK_SUFFIX}"))
    }

    pub fn process_lock_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_PROCESS_LOCK_SUFFIX}"))
    }

    fn claim_chat_process_lock(
        &self,
        identity: &str,
        mode: LockMode,
        purpose: CrossProcessLockPurpose,
    ) -> Result<Option<(HeldFlock, PathBuf)>> {
        validate_chat_identity(identity)?;
        let path = self.process_lock_path(identity);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&path)
            .with_context(|| format!("open chat process fence {}", path.display()))?;
        let metadata = file
            .metadata()
            .with_context(|| format!("inspect chat process fence {}", path.display()))?;
        ensure!(
            metadata.is_file()
                && metadata.uid() == unsafe { libc::geteuid() }
                && metadata.permissions().mode() & 0o077 == 0,
            "chat process fence has unsafe identity, ownership, or permissions"
        );
        match HeldFlock::acquire(file, mode, true, purpose)
            .with_context(|| format!("claim chat process fence {}", path.display()))?
        {
            Ok(lock) => {
                match mode {
                    LockMode::Exclusive => {
                        clear_lock_provenance_at(&path).with_context(|| {
                            format!("clear retired chat process provenance {}", path.display())
                        })?;
                        publish_lock_context(
                            lock.file(),
                            purpose,
                            mode,
                            LockProvenance::ExclusiveAcquisition,
                        )
                        .with_context(|| {
                            format!("publish chat process exclusion {}", path.display())
                        })?;
                    }
                    LockMode::Shared => {
                        publish_chat_process_provenance(&path, purpose).with_context(|| {
                            format!("publish chat process provenance {}", path.display())
                        })?;
                    }
                }
                Ok(Some((lock, path)))
            }
            Err(_) => Ok(None),
        }
    }

    pub fn probe_chat_process_exclusion(
        &self,
        identity: &str,
    ) -> Result<Option<ChatProcessExclusion>> {
        Ok(self
            .claim_chat_process_lock(
                identity,
                LockMode::Exclusive,
                CrossProcessLockPurpose::ChatProcessExclusion,
            )?
            .map(|(file, path)| ChatProcessExclusion { file, path }))
    }

    /// [`Self::probe_chat_process_exclusion`] for a host rebuilt after a
    /// crash, waiting up to [`CHAT_PROCESS_EXIT_PATIENCE`] for the killed
    /// processes that still hold their presence to finish exiting.
    pub fn claim_chat_process_exclusion_after_crash(
        &self,
        identity: &str,
    ) -> Result<Option<ChatProcessExclusion>> {
        let path = self.process_lock_path(identity);
        let patience = CHAT_PROCESS_EXIT.within(CHAT_PROCESS_EXIT_PATIENCE);
        loop {
            if let Some(exclusion) = self.probe_chat_process_exclusion(identity)? {
                return Ok(Some(exclusion));
            }
            if CHAT_PROCESS_EXIT.expired(patience.deadline()) {
                return Ok(None);
            }
            #[cfg(any(test, feature = "test-support"))]
            CHAT_PROCESS_EXIT_WAITING.notify();
            if !seeddesk_wait::lock_free(&path, &patience)
                .with_context(|| format!("wait out chat process fence {}", path.display()))?
            {
                return Ok(None);
            }
        }
    }

    /// Claim shared presence for a process tree to inherit. The lease is
    /// handed on, so it ends only once every copy of it is closed.
    pub fn claim_chat_process_presence(&self, identity: &str) -> Result<Option<ChatProcessLease>> {
        Ok(self
            .claim_chat_process_lock(
                identity,
                LockMode::Shared,
                CrossProcessLockPurpose::ChatProcessPresence,
            )?
            .map(|(lock, path)| ChatProcessLease {
                file: lock.into_inherited(),
                path,
            }))
    }

    pub fn claim_chat_quiescence(&self, identity: &str) -> Result<Option<ChatQuiescenceClaim>> {
        let Some(owner) = self.try_claim_chat_ownership(identity)? else {
            return Ok(None);
        };
        let Some(processes) = self.probe_chat_process_exclusion(identity)? else {
            return Ok(None);
        };
        Ok(Some(ChatQuiescenceClaim {
            _owner: owner,
            _processes: processes,
        }))
    }

    pub fn workspace_lock_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_WORKSPACE_LOCK_SUFFIX}"))
    }

    /// Claims workspace lifecycle lock: never waits on a cleanup (refuses, or leaves an archive
    /// request) since deleting build output can be slow, but waits up to `CHAT_LOCK_CLAIM_ATTEMPTS`
    /// for other writes so they aren't misread as deletions.
    pub fn claim_workspace_lifecycle(
        &self,
        identity: &str,
        purpose: CrossProcessLockPurpose,
    ) -> Result<Option<WorkspaceLifecycleClaim>> {
        self.claim_workspace_lifecycle_within(identity, purpose, CHAT_LOCK_CLAIM_ATTEMPTS)
            .inspect(|claim| {
                if claim.is_none() {
                    report_lock_contention(&self.workspace_lock_path(identity), purpose);
                }
            })
    }

    /// Single non-blocking lifecycle claim attempt for reconciliation retries or post-refusal
    /// rechecks; contention here is routine and not reported.
    pub fn try_claim_workspace_lifecycle(
        &self,
        identity: &str,
        purpose: CrossProcessLockPurpose,
    ) -> Result<Option<WorkspaceLifecycleClaim>> {
        self.claim_workspace_lifecycle_within(identity, purpose, 1)
    }

    fn claim_workspace_lifecycle_within(
        &self,
        identity: &str,
        purpose: CrossProcessLockPurpose,
        attempts: u32,
    ) -> Result<Option<WorkspaceLifecycleClaim>> {
        let path = self.workspace_lock_path(identity);
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&path)
            .with_context(|| format!("open chat workspace lifecycle claim {}", path.display()))?;
        if !file
            .metadata()
            .with_context(|| format!("inspect chat workspace lifecycle claim {}", path.display()))?
            .is_file()
        {
            bail!(
                "chat workspace lifecycle claim {} is not a regular file",
                path.display()
            );
        }
        let patience = CHAT_LOCK_CLAIM.within(CHAT_LOCK_CLAIM_RETRY.saturating_mul(attempts));
        for attempt in 0..attempts {
            match HeldFlock::acquire(file, LockMode::Exclusive, true, purpose)
                .with_context(|| format!("claim chat workspace lifecycle {}", path.display()))?
            {
                Ok(lock) => {
                    publish_lock_context(
                        lock.file(),
                        purpose,
                        LockMode::Exclusive,
                        LockProvenance::ExclusiveAcquisition,
                    )
                    .with_context(|| {
                        format!(
                            "publish chat workspace lifecycle acquisition {}",
                            path.display()
                        )
                    })?;
                    return Ok(Some(WorkspaceLifecycleClaim { file: lock }));
                }
                Err((returned, LockAttempt::Interrupted)) => file = returned,
                Err((returned, _)) => {
                    // Treat missing or unpublished lock context as a write; a racing removal
                    // publishes its context immediately.
                    let holder = read_lock_context(&returned)
                        .ok()
                        .flatten()
                        .map(|context| context.purpose);
                    if !lifecycle_claim_waits_for(purpose, holder) {
                        break;
                    }
                    file = returned;
                    // The holder letting go is announced only to a taker
                    // blocked on the lock, which is what this waits in.
                    #[cfg(any(test, feature = "test-support"))]
                    if attempt + 1 < attempts {
                        CHAT_LOCK_CLAIM_WAITING.notify();
                    }
                    if attempt + 1 < attempts
                        && !seeddesk_wait::lock_free(&path, &patience).with_context(|| {
                            format!("wait out chat workspace lifecycle {}", path.display())
                        })?
                    {
                        break;
                    }
                }
            }
        }
        Ok(None)
    }

    pub(super) fn workspace_lifecycle_contention(
        &self,
        identity: &str,
        requested: CrossProcessLockPurpose,
    ) -> anyhow::Error {
        let detail = published_lock_context_detail(&self.workspace_lock_path(identity));
        anyhow::anyhow!(
            "chat {identity}'s workspace lifecycle lock is busy while requesting {}; {detail}",
            requested.as_str()
        )
    }
    pub fn read_owner_record(&self, identity: &str) -> Result<Option<ChatOwnerRecord>> {
        self.read_sidecar::<ChatOwnerRecord>(&self.owner_path(identity))?
            .map(|record| validate_chat_owner_record(record, identity))
            .transpose()
    }

    /// Whether the durable record explicitly says this guardian still owned
    /// the chat when its frontend disappeared. Missing/corrupt records never
    /// authorize recovery; the flock remains the final exclusion boundary.
    pub fn active_owner_matches(&self, identity: &str, ipc_socket: &str) -> Result<bool> {
        Ok(self
            .read_owner_record(identity)?
            .is_some_and(|record| record.active && record.host.ipc_socket_name == ipc_socket))
    }

    pub fn write_owner_host(
        &self,
        identity: &str,
        host: &GuardianHostedChatDescriptor,
        active: bool,
    ) -> Result<()> {
        validate_host_descriptor(host.clone(), identity)?;
        let last_stop = self
            .read_owner_record(identity)?
            .and_then(|record| record.last_stop);
        self.write_owner_record(identity, host, active, last_stop)
    }

    /// Durably records a stop before touching the provider process, atomically replacing owner
    /// transition and request identity together so a crash or lost reply cannot leave an apparently
    /// live conversation with a forgotten stop.
    pub fn record_host_stop(
        &self,
        identity: &str,
        host: &GuardianHostedChatDescriptor,
        request_id: &str,
        fingerprint: [u8; 32],
        explicit: bool,
    ) -> Result<()> {
        ensure!(
            uuid::Uuid::try_parse(request_id)
                .is_ok_and(|uuid| uuid.hyphenated().to_string() == request_id),
            "host stop request ID must be a canonical lowercase UUID"
        );
        self.record_host_stop_observed(identity, host, request_id, fingerprint, explicit, |store| {
            store.ensure_sidecars_durable()
        })
    }

    pub fn record_host_stop_observed(
        &self,
        identity: &str,
        host: &GuardianHostedChatDescriptor,
        request_id: &str,
        fingerprint: [u8; 32],
        explicit: bool,
        fence: impl FnOnce(&Self) -> Result<()>,
    ) -> Result<()> {
        let previous_explicit = self
            .read_owner_record(identity)?
            .and_then(|record| record.last_stop)
            .and_then(|stop| stop.explicit_request_id().map(str::to_owned));
        self.write_owner_record(
            identity,
            host,
            false,
            Some(DurableHostStop {
                request_id: request_id.to_owned(),
                fingerprint,
                explicit,
                last_explicit_request_id: if explicit {
                    Some(request_id.to_owned())
                } else {
                    previous_explicit
                },
            }),
        )?;
        // Stop will terminate the provider immediately after this hook. A
        // visible rename with a deferred directory fsync is therefore not
        // enough: power loss could otherwise forget both the stop receipt and
        // the inactive owner after the provider was already killed.
        fence(self)
    }

    pub fn write_owner_record(
        &self,
        identity: &str,
        host: &GuardianHostedChatDescriptor,
        active: bool,
        last_stop: Option<DurableHostStop>,
    ) -> Result<()> {
        validate_host_descriptor(host.clone(), identity)?;
        let mut contents = serde_json::to_vec(&ChatOwnerRecord {
            schema: CHAT_SIDECAR_SCHEMA,
            host: host.clone(),
            active,
            last_stop,
        })
        .context("encode the chat's owning host")?;
        contents.push(b'\n');
        ensure!(
            contents.len() as u64 <= MAX_CHAT_SIDECAR_BYTES,
            "encoded chat owner exceeds its {MAX_CHAT_SIDECAR_BYTES} byte sidecar limit"
        );
        self.replace_sidecar(&self.owner_path(identity), &contents)
    }

    pub fn claim_chat_ownership(
        &self,
        identity: &str,
        purpose: CrossProcessLockPurpose,
    ) -> Result<Option<ChatOwnerClaim>> {
        let path = self.owner_lock_path(identity);
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&path)
            .with_context(|| format!("open chat ownership claim {}", path.display()))?;
        if !file
            .metadata()
            .with_context(|| format!("inspect chat ownership claim {}", path.display()))?
            .is_file()
        {
            bail!(
                "chat ownership claim {} is not a regular file",
                path.display()
            );
        }
        loop {
            match HeldFlock::acquire(file, LockMode::Exclusive, true, purpose)
                .with_context(|| format!("claim chat ownership {}", path.display()))?
            {
                Ok(lock) => {
                    publish_lock_context(
                        lock.file(),
                        purpose,
                        LockMode::Exclusive,
                        LockProvenance::ExclusiveAcquisition,
                    )
                    .with_context(|| {
                        format!("publish chat ownership acquisition {}", path.display())
                    })?;
                    return Ok(Some(ChatOwnerClaim { _lock: lock }));
                }
                // A signal says nothing about who runs the chat; ask again.
                Err((returned, LockAttempt::Interrupted)) => file = returned,
                // Every holder unlocks when it lets go, so a lock still held
                // has a holder that runs the chat.
                Err(_) => break,
            }
        }
        report_lock_contention(&path, purpose);
        Ok(None)
    }

    pub fn chat_ownership_contention(
        &self,
        identity: &str,
        requested: CrossProcessLockPurpose,
    ) -> anyhow::Error {
        anyhow::anyhow!(
            "chat {identity}'s host lock is busy while requesting {}; {}",
            requested.as_str(),
            published_lock_context_detail(&self.owner_lock_path(identity))
        )
    }

    /// Make one non-blocking ownership attempt for background housekeeping.
    /// A refusal, or a signal interrupting the attempt, simply defers to the
    /// next reconciliation.
    fn try_claim_chat_ownership(&self, identity: &str) -> Result<Option<ChatOwnerClaim>> {
        let path = self.owner_lock_path(identity);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&path)
            .with_context(|| format!("open chat ownership claim {}", path.display()))?;
        if !file
            .metadata()
            .with_context(|| format!("inspect chat ownership claim {}", path.display()))?
            .is_file()
        {
            bail!(
                "chat ownership claim {} is not a regular file",
                path.display()
            );
        }
        let purpose = CrossProcessLockPurpose::ChatOwnershipCleanup;
        match HeldFlock::acquire(file, LockMode::Exclusive, true, purpose)
            .with_context(|| format!("claim chat ownership {}", path.display()))?
        {
            Ok(lock) => {
                publish_lock_context(
                    lock.file(),
                    purpose,
                    LockMode::Exclusive,
                    LockProvenance::ExclusiveAcquisition,
                )
                .with_context(|| {
                    format!("publish chat ownership acquisition {}", path.display())
                })?;
                Ok(Some(ChatOwnerClaim { _lock: lock }))
            }
            Err(_) => Ok(None),
        }
    }
}

/// Package-owned purpose serialized inside a private `HeldFlock` acquisition
/// record (`flake_hunt` and `harness_wishlist`).
pub(crate) trait PrivateLockPurpose: Copy + Serialize + serde::de::DeserializeOwned {
    fn label(self) -> &'static str;
}

/// Static parameters for a private non-blocking `0600` exclusive flock with
/// bounded JSON acquisition provenance.
pub(crate) struct PrivateFlockSpec {
    pub(crate) file_name: &'static str,
    pub(crate) not_private_file: &'static str,
    pub(crate) lock_error: &'static str,
    pub(crate) contended_event: &'static str,
    pub(crate) busy_subject: &'static str,
    /// When `Some`, acquires via `HeldFlock::acquire` so seeded lock contention exercises it; when
    /// `None`, uses direct non-blocking `flock` in `HeldFlock::new` for replaceable-package locks
    /// outside `CrossProcessLockPurpose`.
    pub(crate) core_purpose: Option<CrossProcessLockPurpose>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PrivateAcquisition<P> {
    schema: u32,
    purpose: P,
    mode: LockMode,
    provenance: LockProvenance,
    acquired_unix_ms: u64,
    nonce: String,
    pid: u32,
    tid: u32,
    start_ticks: u64,
    executable_device: u64,
    executable_inode: u64,
}

/// Exclusive private flock held until dropped; drop explicitly unlocks the
/// open file description for all copies inherited across concurrent forks.
#[derive(Debug)]
pub(crate) struct PrivateFlockGuard(#[allow(dead_code)] HeldFlock);

/// Typed error marker separating transient private-lock contention from
/// permanent refusal or filesystem errors when another process holds the lock.
#[derive(Debug)]
pub(crate) struct PrivateLockBusy(String);

impl std::fmt::Display for PrivateLockBusy {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for PrivateLockBusy {}

pub(crate) fn try_acquire_private_flock<P: PrivateLockPurpose>(
    directory: &Path,
    name: &str,
    purpose: P,
    not_private_file: &str,
    lock_error: &'static str,
    core_purpose: Option<CrossProcessLockPurpose>,
) -> Result<std::result::Result<PrivateFlockGuard, File>> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(directory.join(name))?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.nlink() == 1
            && metadata.mode() & 0o077 == 0,
        "{not_private_file}"
    );
    let held = match core_purpose {
        Some(core_purpose) => loop {
            match HeldFlock::acquire(file, LockMode::Exclusive, true, core_purpose)
                .context(lock_error)?
            {
                Ok(held) => break held,
                Err((returned, LockAttempt::Interrupted)) => file = returned,
                Err((returned, _)) => return Ok(Err(returned)),
            }
        },
        None => loop {
            // The calling replaceable package owns its lock purpose and
            // acquisition record, so the standing `CrossProcessLockPurpose`
            // enum has no variant for it; exclusion is still held and released
            // through `HeldFlock`.
            #[allow(clippy::disallowed_methods)]
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                break HeldFlock::new(file);
            }
            match io::Error::last_os_error() {
                error if error.kind() == io::ErrorKind::Interrupted => continue,
                error if error.kind() == io::ErrorKind::WouldBlock => return Ok(Err(file)),
                error => return Err(error).context(lock_error),
            }
        },
    };
    // Best-effort bounded, content-free provenance; the kernel lock is authority.
    let _ = (|| -> Result<()> {
        let executable = fs::metadata("/proc/self/exe")?;
        let pid = std::process::id();
        let record = PrivateAcquisition {
            schema: 1,
            purpose,
            mode: LockMode::Exclusive,
            provenance: LockProvenance::ForkInheritedProcessTreeOrigin,
            acquired_unix_ms: crate::now_unix_ms(),
            nonce: uuid::Uuid::new_v4().simple().to_string(),
            pid,
            tid: u32::try_from(unsafe { libc::syscall(libc::SYS_gettid) })?,
            start_ticks: crate::vm_controller::process_start_ticks(pid)
                .context("Read acquisition process identity")?,
            executable_device: executable.dev(),
            executable_inode: executable.ino(),
        };
        let bytes = serde_json::to_vec(&record)?;
        held.file().set_len(0)?;
        held.file().write_all_at(&bytes, 0)?;
        Ok(())
    })();
    Ok(Ok(PrivateFlockGuard(held)))
}

pub(crate) fn acquire_private_flock<P: PrivateLockPurpose>(
    directory: &Path,
    purpose: P,
    spec: &PrivateFlockSpec,
) -> Result<PrivateFlockGuard> {
    let file = match try_acquire_private_flock(
        directory,
        spec.file_name,
        purpose,
        spec.not_private_file,
        spec.lock_error,
        spec.core_purpose,
    )? {
        Ok(guard) => return Ok(guard),
        Err(file) => file,
    };
    let mut bytes = [0_u8; 2048];
    let context = file
        .read_at(&mut bytes, 0)
        .ok()
        .and_then(|count| serde_json::from_slice::<PrivateAcquisition<P>>(&bytes[..count]).ok());
    let _ = crate::diagnostic_line(format!(
        "{} {}\n",
        spec.contended_event,
        serde_json::json!({"requested_purpose": purpose, "published_acquisition": context})
    ));
    let detail = context.as_ref().map_or_else(
        || "No acquisition details are available.".to_owned(),
        |record| {
            format!(
                "The last published acquisition was to {} at {}, by process {} (thread {}). This record does not prove who currently holds the lock.",
                record.purpose.label(),
                crate::manager_event_timestamp(record.acquired_unix_ms),
                record.pid,
                record.tid
            )
        },
    );
    Err(PrivateLockBusy(format!(
        "{}. Retry shortly to {}. {detail}",
        spec.busy_subject,
        purpose.label()
    ))
    .into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;
    use seeddesk_test_seal::descriptors::ForkedDescriptorHolder;

    #[test]
    fn the_owner_sidecar_tracks_the_exact_authenticated_host() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000000009";
        assert!(store.read_owner_record(identity).unwrap().is_none());
        let first = test_host_descriptor(identity, "i-1-first.sock", 1);
        let second = test_host_descriptor(identity, "i-42-second.sock", 42);
        store.write_owner_host(identity, &first, true).unwrap();
        store.write_owner_host(identity, &second, true).unwrap();
        assert_eq!(
            store.read_owner_record(identity).unwrap().unwrap().host,
            second
        );

        let mut invalid = first;
        invalid.ipc_socket_name = "../evil.sock".to_owned();
        assert!(store.write_owner_host(identity, &invalid, true).is_err());
        seeddesk_atomic_file::write(
            store.owner_path(identity),
            format!(
                r#"{{"schema":{CHAT_SIDECAR_SCHEMA},"socket":"../../evil.sock","active":true}}"#
            ),
        )
        .unwrap();
        assert!(store.read_owner_record(identity).is_err());
    }

    /// Restore pressed while checkout removal still holds the lifecycle claim must queue a request
    /// rather than be refused.
    /// Ensures removals never wait or block callers, and archive changes never wait for merge
    /// manager cleanup.
    #[test]
    fn nothing_waits_for_a_removal_and_a_removal_waits_for_nothing() {
        use CrossProcessLockPurpose::{
            MutatorWorkspaceCleanup, WorkspaceArchiveChange, WorkspaceChatName,
            WorkspaceFrontendDraft, WorkspaceRemoval,
        };
        for requested in [
            WorkspaceArchiveChange,
            WorkspaceFrontendDraft,
            WorkspaceChatName,
        ] {
            assert!(!lifecycle_claim_waits_for(
                requested,
                Some(WorkspaceRemoval)
            ));
            assert!(lifecycle_claim_waits_for(requested, None));
            assert!(lifecycle_claim_waits_for(
                requested,
                Some(WorkspaceFrontendDraft)
            ));
        }
        assert!(!lifecycle_claim_waits_for(
            WorkspaceArchiveChange,
            Some(MutatorWorkspaceCleanup)
        ));
        assert!(lifecycle_claim_waits_for(
            WorkspaceFrontendDraft,
            Some(MutatorWorkspaceCleanup)
        ));
        for holder in [None, Some(WorkspaceRemoval), Some(WorkspaceArchiveChange)] {
            assert!(!lifecycle_claim_waits_for(WorkspaceRemoval, holder));
        }
    }

    /// Every claim on a chat unlocks when it is let go, so a child another
    /// thread was forking at that moment — which holds a copy of every
    /// descriptor until its exec — never makes the chat look taken.
    #[test]
    fn a_released_chat_claim_is_claimable_at_once_while_a_fork_holds_it() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000000029";
        let host = CrossProcessLockPurpose::ChatOwnershipHost;
        let removal = CrossProcessLockPurpose::WorkspaceRemoval;
        let owner = store.claim_chat_ownership(identity, host).unwrap().unwrap();
        let lifecycle = store
            .claim_workspace_lifecycle(identity, removal)
            .unwrap()
            .unwrap();
        let holder = ForkedDescriptorHolder::fork();
        drop(owner);
        drop(lifecycle);
        let owner = store.claim_chat_ownership(identity, host).unwrap();
        assert!(owner.is_some(), "the released ownership stayed held");
        assert!(
            store
                .claim_workspace_lifecycle(identity, removal)
                .unwrap()
                .is_some(),
            "the released workspace lifecycle stayed held"
        );
        drop(owner);
        drop(holder);

        let quiescence = store.claim_chat_quiescence(identity).unwrap().unwrap();
        let _holder = ForkedDescriptorHolder::fork();
        drop(quiescence);
        assert!(
            store.claim_chat_quiescence(identity).unwrap().is_some(),
            "the released quiescence stayed held"
        );
    }

    /// Presence is the one chat lock that ends only by closing: the process
    /// trees it is handed to keep it after this process lets go.
    #[test]
    fn a_presence_lease_holds_the_chat_until_every_copy_is_closed() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000000039";
        let presence = store
            .claim_chat_process_presence(identity)
            .unwrap()
            .unwrap();
        let holder = ForkedDescriptorHolder::fork();
        drop(presence);
        assert!(store
            .probe_chat_process_exclusion(identity)
            .unwrap()
            .is_none());
        drop(holder);
        assert!(store
            .probe_chat_process_exclusion(identity)
            .unwrap()
            .is_some());
    }

    /// Guards against a long-lived host exhausting the fence's provenance set when repeatedly
    /// claiming presence for providers, builds, gates, and VM work over its lifetime.
    #[test]
    fn a_long_lived_host_claims_presence_any_number_of_times() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000000041";
        let own = store
            .claim_chat_process_presence(identity)
            .unwrap()
            .unwrap();
        for _ in 0..MAX_LOCK_PROVENANCE_RECORDS + 16 {
            drop(
                store
                    .claim_chat_process_presence(identity)
                    .unwrap()
                    .unwrap(),
            );
        }
        let path = store.process_lock_path(identity);
        let records = seeddesk_core::lock_diagnostics::read_lock_provenance_at(&path).unwrap();
        assert_eq!(records.len(), 1, "{records:?}");
        drop(own);
        // Exclusion still proves the lineage gone and clears it.
        drop(
            store
                .probe_chat_process_exclusion(identity)
                .unwrap()
                .unwrap(),
        );
        assert!(
            seeddesk_core::lock_diagnostics::read_lock_provenance_at(&path)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn owner_records_validate_activity_and_current_socket_names() {
        let identity = "00000000000000000000000000000019";
        let host = test_host_descriptor(identity, "i-42-current.sock", 42);
        let inactive = ChatOwnerRecord {
            schema: CHAT_SIDECAR_SCHEMA,
            host: host.clone(),
            active: false,
            last_stop: None,
        };
        assert!(
            !validate_chat_owner_record(inactive, identity)
                .unwrap()
                .active
        );
        assert!(validate_chat_owner_record(
            ChatOwnerRecord {
                schema: CHAT_SIDECAR_SCHEMA + 1,
                host: host.clone(),
                active: true,
                last_stop: None,
            },
            identity
        )
        .is_err());
        let mut invalid_host = host;
        invalid_host.ipc_socket_name = "g-42-not-current.sock".to_owned();
        assert!(validate_chat_owner_record(
            ChatOwnerRecord {
                schema: CHAT_SIDECAR_SCHEMA,
                host: invalid_host,
                active: true,
                last_stop: None,
            },
            identity
        )
        .is_err());
    }
}
