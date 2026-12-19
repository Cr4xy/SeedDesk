mod account;
mod asset_repository_list;
mod checkout_watch;
mod children;
mod commands;
mod coordinator;
mod done;
mod flake_gate;
mod gate_wait;
mod ipc;
mod keep_going;
mod landing_wait;
mod messages;
mod observation_inputs;
mod operations;
mod ownership;
mod parked_handover;
#[cfg(test)]
mod parked_handover_tests;
pub(crate) mod parked_turn;
mod portals;
mod protocol_sync;
pub(crate) mod provider;
mod provider_tools;
mod question_routing;
mod readiness;
mod release_check_wait;
mod restart_notice;
mod restart_wait;
#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static HOLD_EXTERNAL_COMPLETIONS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(any(test, feature = "test-support"))]
pub fn external_completions_are_held() -> bool {
    HOLD_EXTERNAL_COMPLETIONS.get()
}

/// Only the external worker is replaced. Admission, fencing, adoption and
/// dispatch remain the host's own; results enter its ordinary channels.
#[cfg(any(test, feature = "test-support"))]
pub struct HeldCompletions(bool);

#[cfg(any(test, feature = "test-support"))]
impl HeldCompletions {
    pub fn new() -> Self {
        Self(HOLD_EXTERNAL_COMPLETIONS.replace(true))
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Default for HeldCompletions {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for HeldCompletions {
    fn drop(&mut self) {
        HOLD_EXTERNAL_COMPLETIONS.set(self.0);
    }
}

#[cfg(test)]
pub mod scheduling_tests;
#[cfg(all(not(test), feature = "test-support"))]
pub mod scheduling_tests {
    pub use super::{external_completions_are_held, HeldCompletions};
}
mod session;
mod snapshot;
mod state;
mod subagent_limits;
mod suspension;
#[cfg(test)]
pub(crate) mod test_support;
mod tick;
mod usage;
mod vm;
mod workspace;

use account::recorded_provider_account;
pub use asset_repository_list::AssetRepositoryListFollow;
#[cfg(any(test, feature = "test-support"))]
pub use children::plan_read_child_view;
pub use commands::{
    discarded_dispatch_report, AdmittedHostCommand, HostCommandReservation, HostedChat,
};
pub use messages::{CarriedNotice, PendingDelivery, PendingMessage, QueuedMessageRecord};
pub use observation_inputs::ObservationInputs;
pub use operations::{
    HandoverPreparation, HandoverProviderDisabled, PendingHandoverPreparation,
    PendingRetargetPreparation, RetargetPreparation,
};
pub use ownership::{
    attempt_owner_release, chat_host_may_restore_without_provider, chat_host_queue_recovery,
    durably_activate_chat_owner, durably_release_chat_owner, release_failed_chat_host_start,
    restore_failed_chat_host_recovery, validate_chat_host_recovery_fence, ChatHostQueueRecovery,
    OwnerReleaseAttempt, OwnerReleaseRetry,
};
#[cfg(any(test, feature = "test-support"))]
pub use parked_turn::PARKED_TURN;
pub use protocol_sync::{AutomaticProtocolSyncPending, AutomaticProtocolSyncResult};
pub use provider::{
    finish_provider_writer_admission, provider_writer_admission_was_rejected, AgentRunner,
    HostProviderRecoveryRetry, HostTranscriptRecoveryRetry, ProviderAdmissionRetry,
};
pub use restart_notice::{note_the_restart_above, recover_restart_notice};
pub use session::ChatSession;
pub use state::{resumed_chat_diagnostic_line, ChatHostRuntime};
pub use usage::BackgroundQuiescence;
#[cfg(any(test, feature = "test-support"))]
pub use workspace::inspect_chat_sidecar;
pub use workspace::{
    archived_chat_artifacts_may_exist, chat_workspace_is_present, delegated_conflict_status_text,
    expire_awaited_chats, inspect_workspace_observation, load_chat_catalog_entry,
    merge_untested_status, missing_log_proves_chat_deleted, read_awaited_chats,
    spawn_chat_store_observation, spawn_shared_workspace_observation, workspace_path_is_present,
    workspace_status_text, AwaitedChatObservation, AwaitedChatRead, ChatCatalogRecords,
    ChatSidecarQuery, ChatStoreObservationResult, HostWorkspaceObservationPending,
    LoadedChatCatalogEntry, WorkspaceObservation, WorkspaceObservationResult, APPROVED_STATUS,
    APPROVED_UNTESTED_STATUS, CHECK_REQUIRED_STATUS, NO_CHANGES_STATUS, PREVIEW_LOADED_STATUS,
    READY_TO_TRY_STATUS,
};

use crate::{
    diagnostic_line, elapsed_milliseconds, poll_terminated_child_reaper,
    reap_adopted_sandbox_children_nonblocking, ChatHostBootstrap, ChatStartupRefusalReason,
    ChatStore, MAX_ADOPTED_CHILD_REAPS_PER_HOST_POLL,
};
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use std::{io, io::Read, time::Duration};

/// Agent output is important, but it is never allowed to own the GUI thread.
/// A turn visits every chat in round-robin order and takes at most this many
/// events from any one of them before giving the Wayland socket another turn.
pub const MAX_AGENT_EVENTS_PER_CHAT_POLL: usize = 8;
pub const MAX_SHARED_CHAT_LOG_OPENS_PER_POLL: usize = 4;
/// Per-pass budget for catalog discovery on the shared worker (64 chats / 40ms max) so large stores
/// yield to sidecar reads and change notices instead of blocking them.
pub const MAX_CATALOG_CHAT_LOG_OPENS_PER_PASS: usize = 64;
pub const MAX_CATALOG_CHAT_LOG_OPEN_TIME: Duration = Duration::from_millis(40);
/// Sidecars are sampled in bounded rotating batches (16 per poll) so stores with thousands of chats
/// never turn a Wayland dispatch into thousands of filesystem ops.
pub const MAX_SHARED_SIDECARS_PER_OBSERVATION: usize = 16;
/// Prioritizes up to 64 recently changed chats ahead of sidecar rotation so cross-window actions
/// (even archiving a screenful at once) converge in one turn while staying bounded.
pub const MAX_NOTICED_SIDECARS_PER_OBSERVATION: usize = 64;
pub const WORKSPACE_REFRESH_INTERVAL: Duration = Duration::from_secs(1);

/// Wait timeout (10m) for background tasks after a turn; resets whenever the running task set
/// changes, and on expiry unblocks post-turn observation, offers, and queued messages.
pub const BACKGROUND_TASK_QUIESCENCE_GRACE: Duration = Duration::from_secs(10 * 60);
/// Broker re-check interval (1s) for preview liveness; Super+W or another chat's Try invalidates
/// the activation token externally, so Approve must track live identity rather than the local
/// previewed flag.
pub const PREVIEW_LIVENESS_INTERVAL: Duration = Duration::from_secs(1);
pub const NESTED_VM_BOOTSTRAP_REVISION_ENV: &str = "SEEDDESK_MUTATOR_BOOTSTRAP_REVISION";
pub const NESTED_VM_BOOTSTRAP_ARTIFACTS_ENV: &str = "SEEDDESK_MUTATOR_BOOTSTRAP_ARTIFACTS";
pub const MAX_GATE_LIFECYCLE_EVENTS_PER_TICK: usize = 8;
/// Grace period (10s) for delivering a prepare-chat decision to the waiting client before reaping
/// and resuming; only needs to outlast the connection thread's bounded write.
pub const PREPARE_CHAT_LIVE_OUTCOME_GRACE: Duration = Duration::from_secs(10);
/// The connection thread's write of a prepare-chat decision to the requesting
/// client, which [`PREPARE_CHAT_LIVE_OUTCOME_GRACE`] bounds.
pub const PREPARE_CHAT_LIVE_OUTCOME: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.prepare_chat_live_outcome");
pub const PREPARE_CHAT_TRANSACTION_SCHEMA: u32 = 2;
pub const PROPOSAL_CONFLICT_INSTRUCTION_ITEM_PREFIX: &str =
    "seeddesk:proposal-conflict-instruction-v1:";
pub const MERGE_REPAIR_INSTRUCTION_ITEM_PREFIX: &str = "seeddesk:merge-repair-instruction-v1:";
pub const CHAT_HOST_BOOTSTRAP_VERSION: u32 = 3;
pub const MAX_CHAT_HOST_BOOTSTRAP_BYTES: u64 = 64 * 1024;
/// A transcript cache projection; complete messages remain in the log.
pub const MAX_CHAT_HOST_SNAPSHOT_TEXT_BYTES: usize = 128 * 1024;
pub const MAX_CHAT_HOST_SNAPSHOT_FIELD_BYTES: usize = 16 * 1024;
pub const MAX_CHAT_HOST_REQUESTS_PER_TICK: usize = 64;
/// How long the provider operation blocks in the diagnostic client. This is
/// not a consent lifetime: at the deadline the provider is reaped while the
/// durable card and frozen snapshot remain actionable.
pub const DIAGNOSTIC_PROVIDER_WAIT_LIFETIME: Duration = Duration::from_secs(120);
pub const DIAGNOSTIC_LIVE_OUTCOME_GRACE: Duration = Duration::from_secs(10);
/// The connection thread's write of a diagnostic decision to the requesting
/// client, which [`DIAGNOSTIC_LIVE_OUTCOME_GRACE`] bounds.
pub const DIAGNOSTIC_LIVE_OUTCOME: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.diagnostic_live_outcome");
pub const DIAGNOSTIC_TRANSACTION_SCHEMA: u32 = 1;
pub const DIAGNOSTIC_BACKEND_RETENTION_NOTICE: &str =
    "Frozen copy kept privately until decision; chat/provider may retain after share; source unchanged.";
pub const DIAGNOSTIC_ATTACHMENT_RETENTION_NOTICE: &str =
    "Frozen copy kept privately until decision; chat/provider may retain after share; source unchanged.";
pub const OWNER_RELEASE_RETRY_INITIAL: Duration = Duration::from_millis(250);
pub const OWNER_RELEASE_RETRY_MAX: Duration = Duration::from_secs(30);
pub const SHARED_SUBMISSION_RETRY_MAX: Duration = Duration::from_secs(30);
pub const HANDOVER_PROVIDER_EXIT_PENDING: &str =
    "the previous model is still exiting; retry the exact handover UUID";
pub const RETARGET_PROVIDER_EXIT_PENDING: &str =
    "the original model is still exiting; retry the exact prepared opening UUID";
/// A merge is refused, not lost, while the agent is writing the worktree it
/// would move. The frontend holds the exact operation and offers it again once
/// the turn ends, so one click still merges.
pub const MERGE_AGENT_STILL_WORKING: &str =
    "the chat's agent is working in that worktree; retry the exact merge UUID";
/// Conversion waits for the active turn rather than mutating mid-turn; the frontend holds the exact
/// UUID and re-offers it once the turn ends.
pub const TO_MIXED_AGENT_STILL_WORKING: &str =
    "the chat's agent is still working; retry the exact conversion UUID";
/// Making a mixed chat solo waits for the turn under way the same way. The
/// frontend holds it by this exact text, says so once, and offers it again.
pub const TO_SOLO_AGENT_STILL_WORKING: &str =
    "the chat's agent is still working; retry the exact solo conversion UUID";
/// Waits for the previous model's process to exit before handing the worktree to another model; the
/// frontend retries silently without surfacing a wait message.
pub const TO_SOLO_PROVIDER_EXIT_PENDING: &str =
    "the model that spoke last is still exiting; retry the exact solo conversion UUID";
pub const PROVIDER_ADMISSION_RETRY_INITIAL: Duration = Duration::from_millis(250);
pub const PROVIDER_ADMISSION_RETRY_MAX: Duration = Duration::from_secs(30);
pub const HOST_PROVIDER_RECOVERY_RETRY_INITIAL: Duration = Duration::from_millis(250);
pub const HOST_PROVIDER_RECOVERY_RETRY_MAX: Duration = Duration::from_secs(30);
pub const HOST_PROVIDER_RECOVERY_STABLE_WINDOW: Duration = Duration::from_secs(30);
pub const HOST_TRANSCRIPT_RECOVERY_RETRY_INITIAL: Duration = Duration::from_millis(250);
pub const HOST_TRANSCRIPT_RECOVERY_RETRY_MAX: Duration = Duration::from_secs(30);
pub const CHAT_HOST_NONCE_BYTES: usize = 32;
/// Fast-path probe deadline (60s) for a newly requested chat to publish its transcript; past it,
/// ordinary bounded catalog discovery still finds the row.
pub const AWAITED_CHAT_PROBE_LIFETIME: Duration = Duration::from_secs(60);

/// Index immediately after the user's last recorded Stop line. Idle Stops write no line, so a new
/// host only observes Stops that ended a running agent.
fn person_stop_in(core: &crate::ConversationCore) -> Option<usize> {
    core.messages
        .iter()
        .rposition(|message| {
            matches!(message.speaker, crate::Speaker::System)
                && (message.text == crate::EMPTY_CHAT_STOPPED_MESSAGE
                    || crate::AgentModel::DURABLE.into_iter().any(|model| {
                        message.text == crate::mixed_agent_ended_message(model, "you stopped it")
                    }))
        })
        .map(|index| core.transcript_base + index + 1)
}

/// Deduplicates repeated tick failures: returns the error only when it differs from the previous
/// tick's remembered reason, resetting after any success.
fn newly_failing(remembered: &mut Option<String>, outcome: Result<()>) -> Option<String> {
    let problem = outcome.err().map(|error| format!("{error:#}"));
    let report = problem
        .clone()
        .filter(|problem| remembered.as_ref() != Some(problem));
    *remembered = problem;
    report
}

pub fn read_chat_host_bootstrap() -> Result<ChatHostBootstrap> {
    let mut bytes = Vec::new();
    io::stdin()
        .take(MAX_CHAT_HOST_BOOTSTRAP_BYTES + 1)
        .read_to_end(&mut bytes)
        .context("read chat-host bootstrap")?;
    ensure!(
        bytes.len() as u64 <= MAX_CHAT_HOST_BOOTSTRAP_BYTES,
        "chat-host bootstrap exceeds its bounded frame"
    );
    let mut deserializer = serde_json::Deserializer::from_slice(&bytes);
    let bootstrap =
        ChatHostBootstrap::deserialize(&mut deserializer).context("decode chat-host bootstrap")?;
    deserializer
        .end()
        .context("reject trailing chat-host bootstrap data")?;
    Ok(bootstrap)
}

/// Persists known startup refusal reasons (including transient capacity waits) so the window stops
/// blind retries; unknown errors are omitted so retries continue, and write failures are
/// best-effort.
fn record_startup_refusal(bootstrap: &ChatHostBootstrap, error: &anyhow::Error) {
    let Some((reason, detail)) = ChatStartupRefusalReason::of(error) else {
        return;
    };
    let recorded = ChatStore::open(&bootstrap.project_root).and_then(|store| {
        store.write_chat_startup_refusal(&bootstrap.identity, reason, detail, crate::now_unix_ms())
    });
    let _ = diagnostic_line(format!(
        "mutator_chat_startup_refused chat={} reason={reason} recorded={}\n",
        bootstrap.identity,
        recorded.is_ok()
    ));
}

pub fn run_mutator_chat_host() -> Result<()> {
    let started = seeddesk_core::clock::measurement();
    let bootstrap = read_chat_host_bootstrap()?;
    ensure!(
        unsafe { libc::getppid() } == bootstrap.guardian_pid as libc::pid_t,
        "chat-host guardian disappeared before bootstrap"
    );
    // A Quarantine chat's host may write what its agent read, so its whole
    // standard error goes to the chat's private log before any thread starts
    // or the store is opened, and never to the shared component log.
    let _sealed_stderr = crate::seal_quarantine_chat_host_stderr(
        &ChatStore::directory_for(&bootstrap.project_root)?,
        &bootstrap.identity,
    )?;
    if unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1) } != 0 {
        return Err(io::Error::last_os_error()).context("make chat host a child subreaper");
    }
    use std::os::fd::AsFd;
    let wake = crate::events::subscribe()?;
    let gate = crate::gate::GATE_ACTIVITY.subscribe()?;
    let children = crate::events::children::Children::new()?;
    let store = ChatStore::open(&bootstrap.project_root)?;
    let mut changes = crate::events::store::StoreWatch::new(store.clone())?;
    let mut role_inputs = readiness::role_inputs(&store, &bootstrap.identity)?;
    let (mut related, mut large_family) = readiness::child_inputs(&store, &bootstrap.identity)?;
    let mut runtime = match ChatHostRuntime::open(&bootstrap) {
        Ok(runtime) => {
            // Best effort: a refusal left behind is only ever believed for a
            // start that failed after it was written.
            if let Ok(store) = ChatStore::open(&bootstrap.project_root) {
                let _ = store.clear_chat_startup_refusal(&bootstrap.identity);
            }
            runtime
        }
        Err(error) => {
            record_startup_refusal(&bootstrap, &error);
            return Err(error);
        }
    };
    let mut workspace_changes = seeddesk_wait::Paths::new(readiness::workspace_paths(&runtime))
        .context("subscribe to chat-host workspace inputs")?;
    let mut parked_turn_yield = seeddesk_wait::Paths::new(runtime.parked_turn_yield_paths())
        .context("subscribe to parked Gemini turn yield")?;
    let mut release_check_changes = seeddesk_wait::Paths::new(runtime.release_check_watch_paths())
        .context("subscribe to watched Release Gate runs")?;
    runtime.observation_inputs = ObservationInputs::watching(&runtime.host.session.workspace);
    runtime.note_startup_checkout_departures();
    // The store watch above reports every change of a child record from here on.
    runtime.child_index.follow();
    runtime.request_workspace_observation(true);
    // Best-effort after ownership and IPC are live: a broken log sink must not return an error that
    // makes the guardian tear down a healthy chat.
    let _ = diagnostic_line(format!(
        "mutator_chat_host_started chat={} guardian_pid={} host_pid={} epoch={} ipc={} elapsed_ms={}\n",
        bootstrap.identity,
        bootstrap.guardian_pid,
        std::process::id(),
        bootstrap.guardian_epoch,
        bootstrap.ipc_socket_name,
        elapsed_milliseconds(started),
    ));
    loop {
        // Clear before consuming authoritative queues. A publication racing
        // their drain remains readable for the next wait.
        wake.clear()?;
        gate.clear()?;
        children.clear()?;
        if workspace_changes
            .replace(readiness::workspace_paths(&runtime))
            .context("replace chat-host workspace subscriptions")?
        {
            if let Some(wait) = runtime.suspension.restart_mut() {
                wait.next_check = seeddesk_core::clock::behaviour();
            }
            runtime.asset_repository_list.invalidate();
            runtime.request_workspace_observation(true);
        }
        if runtime
            .observation_inputs
            .follow(&runtime.host.session.workspace)
        {
            runtime.request_workspace_observation(false);
        }
        runtime.tick();
        if runtime.ready_to_exit()? {
            let _ = diagnostic_line(format!(
                "mutator_chat_host_stopped chat={} guardian_pid={} host_pid={}\n",
                bootstrap.identity,
                bootstrap.guardian_pid,
                std::process::id(),
            ));
            return Ok(());
        }
        poll_terminated_child_reaper();
        if reap_adopted_sandbox_children_nonblocking(MAX_ADOPTED_CHILD_REAPS_PER_HOST_POLL)
            == MAX_ADOPTED_CHILD_REAPS_PER_HOST_POLL
        {
            crate::events::notify();
        }
        let _ = parked_turn_yield
            .replace(runtime.parked_turn_yield_paths())
            .context("replace parked Gemini turn yield subscription")?;
        let release_check_subscribed = release_check_changes
            .replace(runtime.release_check_watch_paths())
            .context("replace watched Release Gate run subscriptions")?;
        if runtime.has_pending_parked_turn_yield() || release_check_subscribed {
            // Re-run one pass after subscribing to newly watched Release Gate
            // records so changes that landed before inotify armed are observed.
            continue;
        }
        loop {
            let mut fds = vec![
                (wake.as_fd(), seeddesk_wait::Interest::Readable),
                (gate.as_fd(), seeddesk_wait::Interest::Readable),
                (children.as_fd(), seeddesk_wait::Interest::Readable),
                (changes.as_fd(), seeddesk_wait::Interest::Readable),
                (workspace_changes.as_fd(), seeddesk_wait::Interest::Readable),
                (parked_turn_yield.as_fd(), seeddesk_wait::Interest::Readable),
                (
                    release_check_changes.as_fd(),
                    seeddesk_wait::Interest::Readable,
                ),
            ];
            let release_check_supervisors = fds.len()..fds.len() + {
                let descriptors = runtime.release_check_supervisor_fds();
                let count = descriptors.len();
                fds.extend(
                    descriptors
                        .into_iter()
                        .map(|fd| (fd, seeddesk_wait::Interest::Readable)),
                );
                count
            };
            let observation_inputs = fds.len()..fds.len() + {
                let descriptors = runtime.observation_inputs.descriptors();
                let count = descriptors.len();
                fds.extend(
                    descriptors
                        .into_iter()
                        .map(|fd| (fd, seeddesk_wait::Interest::Readable)),
                );
                count
            };
            fds.extend(
                runtime
                    .host
                    .session
                    .build_broker
                    .request_readiness()
                    .into_iter()
                    .map(|fd| (fd, seeddesk_wait::Interest::Readable)),
            );
            if let Some(cancel) = runtime.fleet_cancellation() {
                fds.push((cancel, seeddesk_wait::Interest::Readable));
            }
            match seeddesk_wait::first_ready(&fds, &readiness::Deadline::for_runtime(&runtime))? {
                Some(3) => {
                    let changed = changes.take()?;
                    if changed.relationships || changed.resync {
                        runtime.child_index.invalidate();
                    }
                    let own = changed.metadata.contains(&bootstrap.identity);
                    let inherited = changed
                        .metadata
                        .iter()
                        .any(|identity| role_inputs.contains(identity));
                    let child_relation_changed = changed.relationships
                        && (inherited
                            || changed.metadata.iter().any(|identity| {
                                related.contains(identity)
                                    || store.read_child_setting(identity).map_or(true, |child| {
                                        child
                                            .is_some_and(|child| child.parent == bootstrap.identity)
                                    })
                            }));
                    if child_relation_changed {
                        (related, large_family) =
                            readiness::child_inputs(&store, &bootstrap.identity)?;
                        runtime.next_children_poll = seeddesk_core::clock::behaviour();
                    }
                    if own || inherited || changed.resync || changed.settings {
                        runtime.next_children_poll = seeddesk_core::clock::behaviour();
                        runtime.host.session.next_subagent_limit_poll =
                            seeddesk_core::clock::behaviour();
                        runtime.vm_archive_dirty = true;
                        runtime.keep_going.dirty = true;
                        if changed.relationships || changed.resync {
                            role_inputs = readiness::role_inputs(&store, &bootstrap.identity)?;
                        }
                        if changed.resync {
                            (related, large_family) =
                                readiness::child_inputs(&store, &bootstrap.identity)?;
                        }
                        runtime.poll_flake_gate(true);
                        break;
                    }
                    if changed
                        .chats
                        .iter()
                        .any(|identity| related.contains(identity))
                        || child_relation_changed
                        || (large_family
                            && (changed.relationships
                                || changed.metadata.iter().any(|identity| {
                                    store.read_child_setting(identity).map_or(true, |child| {
                                        child
                                            .is_some_and(|child| child.parent == bootstrap.identity)
                                    })
                                })))
                    {
                        runtime.next_children_poll = seeddesk_core::clock::behaviour();
                        break;
                    }
                }
                Some(4) => {
                    if workspace_changes
                        .take()
                        .context("observe chat-host workspace inputs")?
                    {
                        if let Some(wait) = runtime.suspension.restart_mut() {
                            wait.next_check = seeddesk_core::clock::behaviour();
                        }
                        runtime.host.session.workspace_observation_epoch = runtime
                            .host
                            .session
                            .workspace_observation_epoch
                            .wrapping_add(1);
                        runtime.next_workspace_refresh = seeddesk_core::clock::behaviour();
                        runtime.asset_repository_list.invalidate();
                        runtime.request_workspace_observation(true);
                        runtime.poll_flake_gate(true);
                        break;
                    }
                }
                Some(5) => {
                    if parked_turn_yield
                        .take()
                        .context("observe parked Gemini turn yield")?
                    {
                        break;
                    }
                }
                Some(6) => {
                    if release_check_changes
                        .take()
                        .context("observe watched Release Gate runs")?
                    {
                        break;
                    }
                }
                Some(index) if release_check_supervisors.contains(&index) => {
                    break;
                }
                Some(index) if observation_inputs.contains(&index) => {
                    let building = runtime.host.session.build_broker.build_in_progress();
                    if runtime
                        .observation_inputs
                        .take(&runtime.host.session.workspace, building)
                    {
                        runtime.request_workspace_observation(false);
                        break;
                    }
                }
                _ => break,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::newly_failing;
    use anyhow::anyhow;

    #[test]
    fn a_failure_repeated_on_every_tick_is_reported_once() {
        let mut remembered = None;
        let full = || Err(anyhow!("another mixed-chat handover is already durable"));
        assert_eq!(
            newly_failing(&mut remembered, full()).as_deref(),
            Some("another mixed-chat handover is already durable")
        );
        for _ in 0..12 {
            assert_eq!(newly_failing(&mut remembered, full()), None);
        }
        assert_eq!(
            newly_failing(&mut remembered, Err(anyhow!("the store is read-only"))).as_deref(),
            Some("the store is read-only")
        );
        assert_eq!(newly_failing(&mut remembered, Ok(())), None);
        assert_eq!(remembered, None);
        assert!(newly_failing(&mut remembered, full()).is_some());
    }
}
