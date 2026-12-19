//! Storage touched by workspace housekeeping must never wait on Wayland's thread.

use super::*;
use crate::harness_wishlist::{MergedWork, WishlistStore};

const MANAGER_STORAGE_RETRY_INTERVAL: Duration = Duration::from_secs(5);

/// One outstanding operation and one bounded reply. Dropping the window does
/// not join a thread that may still be waiting for the filesystem.
pub(super) struct StorageJob<T> {
    receiver: Option<Receiver<Result<T>>>,
}

impl<T: Send + 'static> Default for StorageJob<T> {
    fn default() -> Self {
        Self { receiver: None }
    }
}

impl<T: Send + 'static> StorageJob<T> {
    pub(super) fn is_pending(&self) -> bool {
        self.receiver.is_some()
    }

    pub(super) fn is_ready(&self) -> bool {
        self.receiver.as_ref().is_some_and(Receiver::is_ready)
    }

    pub(super) fn poll(&mut self) -> Option<Result<T>> {
        let result = match self.receiver.as_ref()?.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => {
                Err(anyhow::anyhow!("storage worker stopped before answering"))
            }
        };
        self.receiver = None;
        Some(result)
    }
}

#[derive(Clone)]
pub(super) struct LandingWrite {
    canonical_oid: String,
    previous_oid: Option<String>,
}

#[derive(Clone, Default)]
pub(super) struct ManagerStorageRequest {
    submissions: BTreeMap<String, crate::landing_wait::ManagerLandingRecord>,
    landings: BTreeMap<String, LandingWrite>,
    /// The chats whose work reached the merge area, and when the proposals
    /// that got there were submitted, for the wishlist entries they answer.
    merged: MergedWork,
    /// The chats whose agent marked them done with work still to land, and
    /// the commit of theirs a proposal just landed with: exactly the one the
    /// mark names, which fills it (`crate::done`).
    done_landings: BTreeMap<String, String>,
}

impl ManagerStorageRequest {
    fn is_empty(&self) -> bool {
        self.landings.is_empty()
            && self.merged.is_empty()
            && self.done_landings.is_empty()
            && self.submissions.is_empty()
    }

    /// A newer landing for one chat supersedes its older marker; retirement
    /// remains due even if a later snapshot no longer lists that proposal.
    fn append_newer(&mut self, newer: Self) {
        self.landings.extend(newer.landings);
        self.merged.extend(newer.merged);
        self.done_landings.extend(newer.done_landings);
        self.submissions.extend(newer.submissions);
    }
}

pub(super) struct ManagerStorageResult {
    submissions: Vec<(
        String,
        crate::landing_wait::ManagerLandingRecord,
        Result<()>,
    )>,
    landings: Vec<(String, LandingWrite, Result<bool>)>,
    retired: Result<usize>,
    done_landings: Vec<(String, Result<Option<crate::ChatDone>>)>,
}

fn update_manager_storage(
    store: &ChatStore,
    request: ManagerStorageRequest,
) -> ManagerStorageResult {
    let submissions = request
        .submissions
        .into_iter()
        .map(|(identity, record)| {
            let result = store.write_landed_submission(&record);
            (identity, record, result)
        })
        .collect();
    let landings = request
        .landings
        .into_iter()
        .map(|(identity, write)| {
            let result = store.write_chat_merged_if_unchanged(
                &identity,
                &write.canonical_oid,
                write.previous_oid.as_deref(),
            );
            if matches!(result, Ok(true)) {
                let _ = diagnostic_line(format!(
                    "mutator_chat_merged chat={identity} oid={}\n",
                    write.canonical_oid
                ));
            }
            (identity, write, result)
        })
        .collect();
    let retired = if request.merged.is_empty() {
        Ok(0)
    } else {
        WishlistStore::open(&store.shared_state_directory)
            .and_then(|wishlist| wishlist.retire_merged_chats(&request.merged))
    };
    let done_landings = request
        .done_landings
        .into_iter()
        .map(|(identity, commit)| {
            let result = store.record_done_work_landed(&identity, Some(&commit));
            if matches!(result, Ok(Some(_))) {
                let _ = diagnostic_line(format!(
                    "mutator_chat_done_landed chat={identity} commit={commit}\n"
                ));
            }
            (identity, result)
        })
        .collect();
    ManagerStorageResult {
        submissions,
        landings,
        retired,
        done_landings,
    }
}

pub(super) struct ManagerStorage {
    recorded_submissions: BTreeMap<String, crate::landing_wait::ManagerLandingRecord>,
    job: StorageJob<ManagerStorageResult>,
    queued: ManagerStorageRequest,
    in_flight: ManagerStorageRequest,
    next_attempt: Instant,
}

impl Default for ManagerStorage {
    fn default() -> Self {
        Self {
            recorded_submissions: BTreeMap::new(),
            job: StorageJob::default(),
            queued: ManagerStorageRequest::default(),
            in_flight: ManagerStorageRequest::default(),
            next_attempt: seeddesk_core::clock::behaviour(),
        }
    }
}

impl ManagerStorage {
    pub(super) fn is_ready(&self) -> bool {
        self.job.is_ready()
    }

    pub(super) fn is_due(&self, now: Instant) -> bool {
        self.is_ready()
            || (!self.job.is_pending() && !self.queued.is_empty() && now >= self.next_attempt)
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        (!self.job.is_pending() && !self.queued.is_empty()).then_some(self.next_attempt)
    }
}

impl Mutator {
    /// Capture only in-memory authority here. Directory fences, marker writes
    /// and wishlist reads happen in the worker, including opening the stores.
    pub(super) fn queue_manager_storage(&mut self, snapshot: &ManagerSnapshot) {
        let mut request = ManagerStorageRequest::default();
        let mut newest: BTreeMap<&str, &seeddesk_workflow::merge_manager_protocol::ProposalRecord> =
            BTreeMap::new();
        for proposal in &snapshot.proposals {
            if let Some(identity) = chat_identity_in_proposal(&proposal.chat_id) {
                if matches!(proposal.status, ProposalStatus::Landed { .. })
                    && self.chats.index_of(identity).is_some()
                {
                    let current = newest.entry(identity).or_insert(proposal);
                    if proposal.submitted_unix_ms > current.submitted_unix_ms {
                        *current = proposal;
                    }
                }
            }
        }
        for (identity, proposal) in newest {
            let ProposalStatus::Landed { canonical_oid } = &proposal.status else {
                continue;
            };
            let mut repositories: Vec<_> = proposal
                .repositories
                .iter()
                .map(|part| crate::landing_wait::LandedRepository {
                    name: part.name.clone(),
                    commit: part.commit_oid.clone(),
                })
                .collect();
            repositories.sort_by(|left, right| left.name.cmp(&right.name));
            let record = crate::landing_wait::ManagerLandingRecord {
                chat: identity.to_owned(),
                submission: Some(crate::landing_wait::Submission {
                    commit: proposal.commit_oid.clone(),
                    repositories: repositories.clone(),
                }),
                landed_oid: Some(canonical_oid.clone()),
                landed_repositories: repositories,
                pending: false,
                stopped: None,
                done: false,
            };
            if self
                .workers
                .manager_storage
                .recorded_submissions
                .get(identity)
                != Some(&record)
            {
                request.submissions.insert(identity.to_owned(), record);
            }
        }
        for (identity, canonical_oid) in landed_chat_identities(snapshot) {
            let Some(entry) = self.chats.by_identity(identity) else {
                continue;
            };
            if entry.chat.merged.as_deref() != Some(canonical_oid) {
                request.landings.insert(
                    identity.to_owned(),
                    LandingWrite {
                        canonical_oid: canonical_oid.to_owned(),
                        previous_oid: entry.chat.merged.clone(),
                    },
                );
            }
        }
        request.merged.extend(MergedWork::chats(
            self.chats
                .iter()
                .filter(|entry| entry.chat.merged.is_some())
                .map(ChatEntry::identity),
        ));
        for proposal in &snapshot.proposals {
            if let Some(identity) = chat_identity_in_proposal(&proposal.chat_id) {
                if matches!(
                    proposal.status,
                    ProposalStatus::Integrated { .. } | ProposalStatus::Landed { .. }
                ) {
                    request
                        .merged
                        .proposal(identity, proposal.submitted_unix_ms);
                }
                // Fills an agent's awaiting done mark as soon as the manager reports that exact
                // commit landed, because the manager retires finished proposals within hours and
                // dead-host chats have no host left to observe it.
                if matches!(proposal.status, ProposalStatus::Landed { .. })
                    && self.chats.by_identity(identity).is_some_and(|entry| {
                        entry.chat.done.as_ref().is_some_and(|done| {
                            done.awaits_landing()
                                && done.revision.as_deref() == Some(proposal.commit_oid.as_str())
                        })
                    })
                {
                    request
                        .done_landings
                        .insert(identity.to_owned(), proposal.commit_oid.clone());
                }
            }
        }
        self.workers.manager_storage.queued.append_newer(request);
    }

    pub(super) fn poll_manager_storage(&mut self) {
        if let Some(result) = self.workers.manager_storage.job.poll() {
            let mut retry = mem::take(&mut self.workers.manager_storage.in_flight);
            match result {
                Ok(result) => {
                    for (identity, record, outcome) in result.submissions {
                        match outcome {
                            Ok(()) => {
                                retry.submissions.remove(&identity);
                                if self
                                    .workers
                                    .manager_storage
                                    .queued
                                    .submissions
                                    .get(&identity)
                                    == Some(&record)
                                {
                                    self.workers
                                        .manager_storage
                                        .queued
                                        .submissions
                                        .remove(&identity);
                                }
                                self.workers
                                    .manager_storage
                                    .recorded_submissions
                                    .insert(identity, record);
                            }
                            Err(error) => {
                                let _ = diagnostic_line(format!("mutator_submission_landing_unwritable chat={identity} reason={error:#}"));
                            }
                        }
                    }
                    for (identity, write, outcome) in result.landings {
                        match outcome {
                            Ok(recorded) => {
                                retry.landings.remove(&identity);
                                if !recorded {
                                    if self
                                        .workers
                                        .manager_storage
                                        .queued
                                        .landings
                                        .get(&identity)
                                        .is_some_and(|queued| {
                                            queued.canonical_oid == write.canonical_oid
                                        })
                                    {
                                        self.workers
                                            .manager_storage
                                            .queued
                                            .landings
                                            .remove(&identity);
                                    }
                                    continue;
                                }
                                if let Some(queued) = self
                                    .workers
                                    .manager_storage
                                    .queued
                                    .landings
                                    .get_mut(&identity)
                                {
                                    if queued.previous_oid == write.previous_oid {
                                        queued.previous_oid = Some(write.canonical_oid.clone());
                                    }
                                }
                                let newer_queued = self
                                    .workers
                                    .manager_storage
                                    .queued
                                    .landings
                                    .get(&identity)
                                    .is_some_and(|queued| {
                                        queued.canonical_oid != write.canonical_oid
                                    });
                                if !newer_queued {
                                    self.workers
                                        .manager_storage
                                        .queued
                                        .landings
                                        .remove(&identity);
                                }
                                if let Some(entry) = self.chats.by_identity_mut(&identity) {
                                    // A sidecar observation may already have learned a later
                                    // landing. A delayed reply cannot undo that observation.
                                    if entry.chat.merged == write.previous_oid {
                                        entry.chat.merged = Some(write.canonical_oid);
                                        entry.chat.bump_sidecar_revision();
                                        self.frames.invalidate();
                                    }
                                }
                            }
                            Err(error) => {
                                let _ = diagnostic_line(format!(
                                    "mutator_chat_merged_unwritable chat={identity} reason={}\n",
                                    serde_json::to_string(&format!("{error:#}"))
                                        .unwrap_or_default()
                                ));
                            }
                        }
                    }
                    for (identity, outcome) in result.done_landings {
                        match outcome {
                            Ok(filled) => {
                                retry.done_landings.remove(&identity);
                                if let (Some(filled), Some(entry)) =
                                    (filled, self.chats.by_identity_mut(&identity))
                                {
                                    // Only the mark this fill was asked for
                                    // is replaced: one given or taken away
                                    // since stays as it is.
                                    if entry.chat.done.as_ref().is_some_and(|done| {
                                        done.awaits_landing() && done.revision == filled.revision
                                    }) {
                                        entry.chat.done = Some(filled);
                                        entry.chat.bump_sidecar_revision();
                                        self.frames.invalidate();
                                    }
                                }
                            }
                            Err(error) => {
                                let _ = diagnostic_line(format!(
                                    "mutator_chat_done_unwritable chat={identity} reason={}\n",
                                    serde_json::to_string(&format!("{error:#}"))
                                        .unwrap_or_default()
                                ));
                            }
                        }
                    }
                    match result.retired {
                        Ok(retired) => {
                            retry.merged.clear();
                            if retired > 0 {
                                self.frames.invalidate();
                                let _ = diagnostic_line(format!(
                                    "mutator_wishlist_entries_retired entries={retired}\n"
                                ));
                            }
                        }
                        Err(error) => {
                            let _ = diagnostic_line(format!(
                                "mutator_wishlist_retirement_failed reason={}\n",
                                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                            ));
                        }
                    }
                }
                Err(error) => {
                    let _ = diagnostic_line(format!(
                        "mutator_manager_storage_failed reason={}\n",
                        serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                    ));
                }
            }
            let retry_delay = if retry.is_empty() {
                Duration::ZERO
            } else {
                MANAGER_STORAGE_RETRY_INTERVAL
            };
            retry.append_newer(mem::take(&mut self.workers.manager_storage.queued));
            self.workers.manager_storage.queued = retry;
            self.workers.manager_storage.next_attempt =
                seeddesk_core::clock::behaviour() + retry_delay;
        }
        let storage = &mut self.workers.manager_storage;
        if storage.job.is_pending()
            || storage.queued.is_empty()
            || seeddesk_core::clock::behaviour() < storage.next_attempt
        {
            return;
        }
        // Deleted chats no longer have a row to mark. In particular, a
        // failed write from before deletion must not be retried forever.
        let chats = &self.chats;
        storage
            .queued
            .landings
            .retain(|identity, _| chats.index_of(identity).is_some());
        if storage.queued.is_empty() {
            return;
        }
        let request = storage.queued.clone();
        let store = self.chat_store.clone();
        let (sender, receiver) = mpsc::sync_channel(1);
        // Admits coalesced conditional writes through the window's ordered disk queue so wakeup and
        // close fences cover housekeeping, using `ProgressLabel::silent()` because every manager
        // snapshot queues this and a label would flicker over the open chat's status for one frame.
        let admitted = self.filesystem(
            "manager-storage".to_owned(),
            crate::frontend::filesystem::ProgressLabel::silent(),
            move || Ok(update_manager_storage(&store, request)),
            move |window, result| {
                let _ = sender.try_send(result);
                window.poll_manager_storage();
            },
        );
        let storage = &mut self.workers.manager_storage;
        match admitted {
            Ok(true) => {
                storage.job.receiver = Some(receiver);
                storage.in_flight = mem::take(&mut storage.queued);
            }
            Ok(false) => {}
            Err(error) => {
                storage.next_attempt =
                    seeddesk_core::clock::behaviour() + MANAGER_STORAGE_RETRY_INTERVAL;
                let _ = diagnostic_line(format!(
                    "mutator_manager_storage_start_failed reason={}\n",
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests;
