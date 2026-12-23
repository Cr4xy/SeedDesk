use super::*;
use crate::{diagnostic_timing, elapsed_milliseconds, UsageLimitWait};

/// Build a sidebar `ChatEntry` by reading sidecar records synchronously; only for off-thread or
/// single-chat callers, since catalog discovery reads records on its worker.
pub(crate) fn shared_entry_from_log(store: &ChatStore, log: LoadedChatLog) -> ChatEntry {
    entry_from_catalog(crate::load_chat_catalog_entry(store, log))
}

/// Pure projection into a sidebar `ChatEntry` with no store I/O, because a window adopts thousands
/// of these on its UI thread.
pub(crate) fn entry_from_catalog(loaded: crate::LoadedChatCatalogEntry) -> ChatEntry {
    let crate::LoadedChatCatalogEntry { log, records } = loaded;
    let LoadedChatLog {
        header,
        agent,
        solo,
        messages,
        usage_limit,
        host_command_index,
        classification_notice_revisions,
        transcript_base,
        past_transcript_marks,
        truncated_transcript_ordinals,
        has_agent_input_ever,
        has_spoken_ever,
        has_answered_ever,
        has_replied_ever,
        spoken_title,
        transcript_messages_total,
        tail,
    } = log;
    let mut chat = Chat::new(agent);
    chat.solo = solo;
    chat.has_agent_input_ever = has_agent_input_ever;
    chat.has_spoken_ever = has_spoken_ever;
    chat.has_answered_ever = has_answered_ever;
    chat.has_replied_ever = has_replied_ever;
    chat.spoken_title = spoken_title;
    chat.transcript_messages_total = transcript_messages_total;
    chat.transcript_base = transcript_base;
    chat.past_transcript_marks = past_transcript_marks;
    chat.truncated_transcript_ordinals = truncated_transcript_ordinals;
    chat.messages = messages;
    chat.usage_limit = usage_limit;
    chat.capacity_refusals = usage_limit.map_or(0, UsageLimitWait::capacity_attempts);
    if let Some(wait) = usage_limit {
        chat.status = wait.status();
    }
    chat.host_command_index = host_command_index;
    chat.classification_notice_revisions = classification_notice_revisions;
    chat.trim_retained_transcript_to(64, MAX_INACTIVE_TRANSCRIPT_BYTES);
    chat.repair = header.repair.clone();
    chat.duplicated_from = header
        .duplicated_from
        .zip(header.duplicated_messages)
        .map(|(source, messages)| DuplicatedFrom { source, messages });
    chat.custom_name = records.custom_name;
    match records.subagent_limit {
        Ok(setting) => chat.subagent_limit = setting,
        Err(error) => chat.fail(format!("Could not read the saved subagent limit: {error}")),
    }
    chat.subagent_limit_pending = records.subagent_limit_pending;
    chat.archived = records.archived;
    chat.deleting = records.deleting;
    chat.excuse = records.excuse;
    chat.high_priority = records.high_priority;
    chat.side_queue = records.side_queue;
    chat.auto_merge = records.auto_merge;
    chat.keep_worktree = records.keep_worktree;
    chat.done = records.done;
    match records.coordinator {
        Ok(setting) => chat.coordinator = setting,
        Err(error) => chat.fail(format!(
            "Could not read the saved coordinator setting: {error}"
        )),
    }
    chat.keep_going = records.keep_going;
    chat.path_access = records.path_access;
    chat.child = records.child;
    // A Quarantine record is written before its chat and never removed, so
    // a quarantined chat is listed as one from the first, and one whose
    // record cannot be read stays locked as one.
    chat.quarantine = records.quarantine;
    chat.subtree_collapsed = records.subtree_collapsed;
    chat.plan = records.plan;
    chat.child_report = records.child_report;
    chat.merged = records.merged;
    chat.order = records.order;
    chat.group = records.group;
    chat.spawned_by = records.spawned_by;
    // A question or a message between chats only a running host carries on
    // has its host started again (`Mutator::follow_questions`).
    chat.question_work_on_disk = records.question_routing_work;
    chat.terminal_messages = records.terminal_messages;
    chat.spend = records.spend.spend;
    chat.spend_persisted = records.spend.persisted;
    chat.spend_availability = records.spend.availability;
    chat.spend_availability_known = true;
    // Restores prepared messages until spoken; once in the transcript, the stale store entry is
    // cleared on the next poll.
    let prepared_deferred = match records.prepared {
        PreparedMessagesRead::Loaded(prepared) => {
            chat.prepared = prepared;
            false
        }
        PreparedMessagesRead::Deferred => true,
    };
    chat.fleet = records.fleet;
    chat.start_accounts = records.start_accounts;
    let owner_record = records.owner;
    let owner_recorded = owner_record.is_some();
    let owner_active = owner_record.as_ref().is_some_and(|record| record.active);
    let observed_explicit_stop = owner_record
        .as_ref()
        .and_then(|record| record.last_stop.as_ref())
        .and_then(DurableHostStop::explicit_request_id)
        .map(str::to_owned);
    let host = owner_record
        .filter(|record| record.active)
        .map(|record| record.host);
    let activity_tail = ActivityTail::new(records.activity_path);
    let worktrees_on_demand = header.worktrees_on_demand;
    let mut shared = SharedChat::listed(
        header.uuid,
        header.branch,
        header.worktree,
        header.base_branch,
        header.base_oid,
        header.created_unix_ms,
        SharedChatJournals {
            transcript: tail,
            activity: activity_tail,
        },
    );
    if worktrees_on_demand {
        shared.take_up_workspace_layout();
        // A record that cannot be read leaves the chat shown without its
        // worktree; its host refuses to start over it and says why.
        let recorded = records.worktrees;
        shared.adopt_worktree_record(
            recorded
                .as_ref()
                .and_then(|recorded| recorded.repository(crate::SEEDDESK_REPOSITORY_NAME)),
        );
        if let Some(recorded) = &recorded {
            shared.adopt_app_worktree_records(&recorded.worktrees);
        }
    }
    shared
        .storage
        .restore_worktree_allocated_bytes(records.worktree_allocated_bytes);
    shared
        .storage
        .restore_filesystem_allocated_bytes(records.filesystem_allocated_bytes);
    shared
        .storage
        .restore_allocated_bytes(records.allocated_bytes);
    shared.workspace_present = records.workspace_present;
    shared.owner_socket = records.owner_socket;
    shared.owner_active = owner_active;
    shared.owner_recorded = owner_recorded;
    shared.observed_explicit_stop = observed_explicit_stop;
    shared.host = host;
    shared.pending_diagnostic = records.pending_diagnostic;
    shared.pending_prepared_chat = records.pending_prepared_chat;
    let mut entry = ChatEntry {
        chat,
        shared: Box::new(shared),
        prepared_deferred,
    };
    // The loader verified reclaimed history beside the other records, so an
    // old row settles here rather than starting a cleanup of its own after
    // the window opens. A card still waiting on the person keeps the chat.
    if records.history_reclaimed && !entry.awaits_trusted_decision() {
        entry.shared.settled_workspace_cleanup = Some(WorkspaceCleanupInputs::of(&entry));
        entry.shared.storage.stop_refreshing();
        entry.shared.tail.defer_pending();
        entry.shared.activity_tail.defer_pending();
        entry.chat.trim_retained_transcript_to(1, 0);
        entry.chat.release_inactive_projection();
    }
    entry
}

#[derive(Debug)]
pub(crate) struct PendingTranscriptRestore {
    pub(super) identity: String,
    pub(super) started: Instant,
    pub(super) history_generation: Option<u64>,
    pub(super) result: Receiver<TranscriptRestoreResult>,
    /// Set to stop a whole-chat measurement early, for a read this window
    /// has no other room for; `None` for every other read.
    pub(super) superseded: Option<Arc<std::sync::atomic::AtomicBool>>,
}

#[derive(Debug)]
pub(crate) struct TranscriptRestoreResult {
    pub(crate) identity: String,
    pub(crate) history: Option<HistoryRestoreResult>,
    /// `Ok(None)` means the log exists but its identity line is not complete
    /// yet, which is the same nothing-to-do answer discovery gives.
    pub(crate) outcome: Result<Option<LoadedChatLog>>,
}

#[derive(Debug)]
pub(crate) struct HistoryRestoreResult {
    pub(crate) navigation_only: bool,
    pub(crate) generation: u64,
    pub(crate) minimum_horizon: u64,
    pub(crate) index: Option<crate::HistoryIndex>,
    pub(crate) outcome: Result<Option<crate::HistoryWindow>>,
}

pub(crate) struct HistoryReadRequest {
    pub(crate) identity: String,
    pub(crate) path: PathBuf,
    generation: u64,
    minimum_horizon: u64,
    anchor: crate::HistoryAnchor,
    cached: Option<crate::HistoryIndex>,
    target: Option<crate::HistoryTarget>,
    reuse_window: bool,
    navigation_only: bool,
    layout: crate::HistoryLayoutContext,
    reader: std::sync::Weak<()>,
    /// Set by the window when a press needs the reader this whole-chat
    /// measurement holds ([`PendingTranscriptRestore::superseded`]).
    superseded: Arc<std::sync::atomic::AtomicBool>,
    sender: SyncSender<TranscriptRestoreResult>,
}

impl HistoryReadRequest {
    fn read(self) -> TranscriptRestoreResult {
        let restore_recent = self.navigation_only && self.cached.is_none();
        let (reader, superseded) = (self.reader.clone(), Arc::clone(&self.superseded));
        let current = move || {
            reader.strong_count() > 0 && !superseded.load(std::sync::atomic::Ordering::Acquire)
        };
        let (index, outcome) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if self.reuse_window
                && self.reader.strong_count() > 0
                && self.cached.as_ref().is_some_and(|index| {
                    index.identity == self.identity
                        && index.source_len >= self.minimum_horizon
                        && crate::history_index_source_is_current(index, &self.path)
                            .unwrap_or(false)
                })
            {
                return (self.cached, Ok(None));
            }
            let crate::HistoryReadResult { index, outcome } =
                crate::read_history_window_retaining_index(
                    &self.path,
                    &self.identity,
                    self.cached,
                    self.anchor,
                    self.target.as_ref(),
                    &current,
                );
            let outcome = outcome.and_then(|window| {
                ensure!(
                    window.horizon >= self.minimum_horizon
                        || (window.corrupt_at.is_some()
                            && index
                                .as_ref()
                                .is_some_and(|index| index.source_len >= self.minimum_horizon)),
                    "durable history became shorter than the requested committed prefix"
                );
                Ok(Some(window))
            });
            (index, outcome)
        }))
        .unwrap_or_else(|payload| {
            (
                None,
                Err(anyhow::anyhow!(
                    "reading stored history failed: {}",
                    mutator_panic_detail(payload.as_ref())
                )),
            )
        });
        // Only whole-chat measurement reads (`navigation_only`) lay out every message; interactive
        // opens return the read page in a fraction of a second instead of stalling ~30s on tens of
        // thousands of messages.
        let (index, outcome) = match index {
            Some(index) if self.navigation_only => {
                match self
                    .layout
                    .measure(&self.path, &self.identity, index, &current)
                {
                    Ok(index) => (Some(index), outcome),
                    Err(error) => (None, Err(error)),
                }
            }
            index => (index, outcome),
        };
        // A measurement stopped for a press reports nothing went wrong: the
        // window measures again once the press is answered.
        let outcome =
            if self.navigation_only && self.superseded.load(std::sync::atomic::Ordering::Acquire) {
                Ok(None)
            } else {
                outcome
            };
        TranscriptRestoreResult {
            identity: self.identity,
            // Whole-chat measurements (navigation_only) must not run open_chat_log and overwrite
            // recent catch-up.
            outcome: if restore_recent {
                open_chat_log(&self.path)
            } else {
                Ok(None)
            },
            history: Some(HistoryRestoreResult {
                navigation_only: self.navigation_only,
                generation: self.generation,
                minimum_horizon: self.minimum_horizon,
                index,
                outcome,
            }),
        }
    }

    #[cfg(test)]
    pub(crate) fn measures_whole_chat(&self) -> bool {
        self.navigation_only
    }

    #[cfg(test)]
    pub(crate) fn cached_horizon(&self) -> Option<u64> {
        self.cached.as_ref().map(|index| index.horizon)
    }

    #[cfg(test)]
    pub(crate) fn complete(self) {
        let sender = self.sender.clone();
        sender
            .send(self.read())
            .expect("the window still awaits this history reply");
    }

    #[cfg(test)]
    pub(crate) fn fail(self, reason: &str) {
        self.sender
            .send(TranscriptRestoreResult {
                identity: self.identity,
                outcome: Ok(None),
                history: Some(HistoryRestoreResult {
                    navigation_only: self.navigation_only,
                    generation: self.generation,
                    minimum_horizon: self.minimum_horizon,
                    index: self.cached,
                    outcome: Err(anyhow::anyhow!(reason.to_owned())),
                }),
            })
            .unwrap();
    }
}

#[cfg(test)]
thread_local! {
    static HELD_HISTORY_OWNERS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static HELD_HISTORY_READS: std::cell::RefCell<Option<std::collections::VecDeque<HistoryReadRequest>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) struct HeldHistoryReads;

#[cfg(test)]
impl HeldHistoryReads {
    pub(crate) fn enter() -> Self {
        HELD_HISTORY_OWNERS.with(|owners| {
            if owners.get() == 0 {
                HELD_HISTORY_READS
                    .with(|held| *held.borrow_mut() = Some(std::collections::VecDeque::new()));
            }
            owners.set(owners.get() + 1);
        });
        Self
    }

    pub(crate) fn take(&self) -> HistoryReadRequest {
        self.try_take().expect("the window admitted a history read")
    }

    pub(crate) fn try_take(&self) -> Option<HistoryReadRequest> {
        HELD_HISTORY_READS.with(|held| held.borrow_mut().as_mut().unwrap().pop_front())
    }
}

#[cfg(test)]
impl Drop for HeldHistoryReads {
    fn drop(&mut self) {
        HELD_HISTORY_OWNERS.with(|owners| {
            owners.set(owners.get() - 1);
            if owners.get() == 0 {
                HELD_HISTORY_READS.with(|held| *held.borrow_mut() = None);
            }
        });
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_history_restore(
    identity: String,
    path: PathBuf,
    generation: u64,
    minimum_horizon: u64,
    anchor: crate::HistoryAnchor,
    cached: Option<crate::HistoryIndex>,
    target: Option<crate::HistoryTarget>,
    reuse_window: bool,
    navigation_only: bool,
    layout: crate::HistoryLayoutContext,
    reader: std::sync::Weak<()>,
    superseded: Arc<std::sync::atomic::AtomicBool>,
    sender: SyncSender<TranscriptRestoreResult>,
) -> Result<()> {
    let request = HistoryReadRequest {
        identity,
        path,
        generation,
        minimum_horizon,
        anchor,
        cached,
        target,
        reuse_window,
        navigation_only,
        layout,
        reader,
        superseded,
        sender,
    };
    #[cfg(test)]
    let request = match HELD_HISTORY_READS.with(|held| {
        let mut held = held.borrow_mut();
        if let Some(held) = held.as_mut() {
            held.push_back(request);
            None
        } else {
            Some(request)
        }
    }) {
        None => return Ok(()),
        Some(request) => request,
    };
    thread::Builder::new()
        .name("mutator-history-window".to_owned())
        .spawn(move || {
            let sender = request.sender.clone();
            let _ = sender.send(request.read());
        })
        .map(|_| ())
        .context("start durable history window read")
}

/// Reads a chat's full durable log off the Wayland thread using discovery's loader so front-trimmed
/// history restores whole without diverging parsers, stalling Wayland input/drawing, or replaying
/// via 256-record poll slices (~0.2s/slice).
pub(crate) fn spawn_transcript_restore(
    identity: String,
    path: PathBuf,
    sender: SyncSender<TranscriptRestoreResult>,
) -> Result<()> {
    thread::Builder::new()
        .name("mutator-transcript-restore".to_owned())
        .spawn(move || {
            let outcome =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| open_chat_log(&path)))
                    .unwrap_or_else(|payload| {
                        Err(anyhow::anyhow!(
                            "reading the stored chat history panicked: {}",
                            mutator_panic_detail(payload.as_ref())
                        ))
                    });
            let _ = sender.send(TranscriptRestoreResult {
                identity,
                outcome,
                history: None,
            });
        })
        .map(|_| ())
        .context("start durable transcript restore")
}

/// Checks if restoring from log would reveal more than the projection: either front-trimmed
/// messages (`transcript_base`) or >1 record-slice of arrears (small deltas can lag even when
/// starting at index 0; 1 slice is normal live tail lag).
pub(crate) fn transcript_projection_is_behind(
    shared: &SharedChat,
    core: &ConversationCore,
) -> bool {
    core.transcript_base > 0
        || !core.truncated_transcript_ordinals.is_empty()
        || shared.tail.unread_bytes().unwrap_or(0) > MAX_CHAT_TAIL_READ_BYTES_PER_POLL as u64
}

/// Queues `identity` for transcript restore unless it matches `in_flight` (the active read, kept
/// neither queued nor dropped).
pub(crate) fn queue_transcript_restore(
    queue: &mut VecDeque<String>,
    in_flight: Option<&str>,
    identity: &str,
) -> bool {
    if in_flight == Some(identity) || queue.iter().any(|queued| queued == identity) {
        return false;
    }
    while queue.len() >= MAX_QUEUED_TRANSCRIPT_RESTORES {
        // The reader has moved on from whatever they opened first; the chat
        // they are looking at now is the one at the back.
        queue.pop_front();
    }
    queue.push_back(identity.to_owned());
    true
}

/// Replaces (never adds to) derived counts: transcript_messages_total counts applied records, which
/// the host validates as the exact handover boundary.
pub(crate) fn install_restored_transcript(
    shared: &mut SharedChat,
    chat: &mut Chat,
    log: LoadedChatLog,
) {
    let LoadedChatLog {
        header: _,
        agent,
        solo,
        messages,
        usage_limit,
        host_command_index,
        classification_notice_revisions,
        transcript_base,
        past_transcript_marks,
        truncated_transcript_ordinals,
        has_agent_input_ever,
        has_spoken_ever,
        has_answered_ever,
        has_replied_ever,
        spoken_title,
        transcript_messages_total,
        tail,
    } = log;
    chat.core.agent = agent;
    chat.core.solo = solo;
    chat.core.messages = messages;
    chat.core.usage_limit = usage_limit;
    chat.core.capacity_refusals = usage_limit.map_or(0, UsageLimitWait::capacity_attempts);
    chat.core.host_command_index = host_command_index;
    chat.core.classification_notice_revisions = classification_notice_revisions;
    chat.core.transcript_base = transcript_base;
    chat.core.past_transcript_marks = past_transcript_marks;
    chat.core.truncated_transcript_ordinals = truncated_transcript_ordinals;
    chat.core.has_agent_input_ever = has_agent_input_ever;
    chat.core.has_spoken_ever = has_spoken_ever;
    chat.core.has_answered_ever = has_answered_ever;
    chat.core.has_replied_ever = has_replied_ever;
    chat.core.spoken_title = spoken_title;
    chat.core.transcript_messages_total = transcript_messages_total;
    // Selection indexes the retained window (must reset), whereas scroll targets a durable message
    // and survives.
    chat.core.transcript_selection_invalidated = true;
    chat.invalidate_layout();
    // Preserve shared.tail.path: publication recovery may have rebound it to the final path while
    // in flight (same inode).
    let path = std::mem::take(&mut shared.tail.path);
    shared.tail = tail;
    shared.tail.path = path;
    // This read reached further into the log than the polls it replaces, so it
    // can be what first shows a waiting message as said.
    project_queued_messages(shared, chat);
}

pub(crate) fn tail_shared_chat(shared: &mut SharedChat, chat: &mut Chat) -> bool {
    tail_shared_chat_with_pending_limit(shared, chat, usize::MAX)
}

pub(crate) fn tail_shared_chat_with_pending_limit(
    shared: &mut SharedChat,
    chat: &mut Chat,
    pending_limit: usize,
) -> bool {
    let (records, problem) = {
        let mut timing = super::operation_performance::span(Operation::TranscriptIngest);
        timing.items(chat.messages.len());
        let result = shared.tail.take_complete_lines_with_pending_limit(
            pending_limit.saturating_sub(shared.activity_tail.retained_pending_bytes()),
        );
        timing.units(result.0.len());
        result
    };
    let mut apply = super::operation_performance::span(Operation::TranscriptApply);
    apply.items(chat.messages.len());
    apply.units(records.len());
    let mut changed = false;
    for record in &records {
        let applied = chat.apply_record(record);
        if applied
            && matches!(
                record,
                TranscriptRecord::User { .. } | TranscriptRecord::Instruction { .. }
            )
        {
            // An in-flight snapshot may predate this input record, so require 2 snapshots before
            // settling.
            shared.agent_input_snapshots_awaited = if shared.pending_host_snapshot { 2 } else { 1 };
            shared.probe_requested = true;
        }
        changed |= applied;
    }
    if let Some(problem) = problem {
        chat.messages.push(ChatMessage {
            speaker: Speaker::System,
            text: format!("Error: {problem}"),
            item_id: None,
            model: None,
            at_unix_ms: Some(now_unix_ms()),
        });
        changed = true;
    }
    drop(apply);
    let activity_pending_limit = pending_limit.saturating_sub(shared.tail.pending.capacity());
    let (activities, activity_problem) = {
        let mut timing = super::operation_performance::span(Operation::TranscriptIngest);
        timing.items(chat.messages.len());
        let result = shared
            .activity_tail
            .take_complete_lines(&shared.identity, activity_pending_limit);
        timing.units(result.0.len());
        result
    };
    let mut apply = super::operation_performance::span(Operation::TranscriptApply);
    apply.items(chat.messages.len());
    apply.units(activities.len());
    for activity in &activities {
        changed |= chat.activity.apply(activity);
    }
    if let Some(problem) = activity_problem {
        if chat.activity_problem.as_deref() != Some(problem.as_str()) {
            chat.activity_problem = Some(problem);
            chat.invalidate_layout();
            changed = true;
        }
    }
    if changed {
        chat.trim_retained_transcript();
        chat.refresh_held_reader();
        // Reconcile queued outbox messages now because newly tailed log entries may already include
        // a pending message while the next outbox snapshot is seconds away, avoiding duplicate
        // display.
        project_queued_messages(shared, chat);
    }
    changed
}

pub(crate) fn project_queued_messages(shared: &SharedChat, chat: &mut Chat) -> bool {
    // An opening this window sent stands where it is, but as on its way from
    // the keystroke on, rather than as written until a host comes up seconds
    // later to accept it.
    let opening_on_its_way = shared
        .pending_submission
        .as_ref()
        .is_some_and(|pending| pending.opening.is_some());
    let opening_changed = chat.opening_on_its_way != opening_on_its_way;
    if opening_changed {
        chat.opening_on_its_way = opening_on_its_way;
        chat.invalidate_layout();
    }
    let changed = stand_queued_messages(
        &shared.host_queued,
        shared
            .accepted_submissions
            .iter()
            .map(|(_, accepted)| accepted),
        // A prepared opening already stands in the conversation as the opening
        // it still is, and goes back to being one if it is refused.
        shared
            .pending_submission
            .as_ref()
            .filter(|pending| pending.opening.is_none()),
        chat,
    ) || opening_changed;
    let before = chat.queued.len();
    chat.queued.retain(|message| {
        !shared
            .withdrawn_origins
            .iter()
            .any(|origin| origin == message.origin())
    });
    if chat.queued.len() != before {
        chat.invalidate_layout();
        true
    } else {
        changed
    }
}

/// Checks if the host dropped a previously standing message from its outbox (either written to the
/// log or rejected with a reason), so callers can read the log immediately instead of waiting for
/// the next poll rotation.
pub(crate) fn host_released_a_standing_message(shared: &SharedChat, chat: &Chat) -> bool {
    chat.queued.iter().any(|message| {
        let origin = message.origin();
        !shared
            .host_queued
            .iter()
            .any(|held| held.origin() == origin)
            && !shared
                .accepted_submissions
                .iter()
                .any(|(_, accepted)| accepted.origin() == origin)
            && shared
                .pending_submission
                .as_ref()
                .is_none_or(|pending| submitted_item_prefix(&pending.request_id) != origin)
    })
}

/// Merges host outbox, accepted, and pending local submissions deduplicated by wire request UUID,
/// filtering out any message already present in the transcript because outbox snapshots lag behind
/// the log by seconds.
pub(crate) fn stand_queued_messages<'a>(
    host_queued: &[QueuedMessage],
    accepted: impl IntoIterator<Item = &'a QueuedMessage>,
    submitted: Option<&PendingSharedSubmission>,
    chat: &mut Chat,
) -> bool {
    let mut queued = host_queued.to_vec();
    let stand = |message: QueuedMessage, queued: &mut Vec<QueuedMessage>| {
        if !queued.iter().any(|held| held.origin() == message.origin()) {
            queued.push(message);
        }
    };
    for accepted in accepted {
        stand(accepted.clone(), &mut queued);
    }
    if let Some(submitted) = submitted {
        stand(
            QueuedMessage {
                item: submitted_item_prefix(&submitted.request_id),
                text: submitted.text.clone(),
            },
            &mut queued,
        );
    }
    queued.retain(|message| !chat.carries_submitted_message(message.origin()));
    if chat.queued == queued {
        return false;
    }
    chat.queued = queued;
    chat.invalidate_layout();
    true
}

#[cfg(test)]
pub(crate) fn restore_stored_chats(
    store: &ChatStore,
) -> Result<(Vec<ChatEntry>, BTreeSet<String>)> {
    let mut entries = Vec::new();
    let mut unreadable = BTreeSet::new();
    let mut tail_retained = 0usize;
    for (identity, path) in store.scan_chat_logs()? {
        match open_chat_log(&path) {
            Ok(Some(log)) => {
                if log.header.uuid != identity {
                    let _ = diagnostic_line(format!(
                        "mutator_chat_log_unreadable path={} reason=identity-mismatch\n",
                        path.display()
                    ));
                    unreadable.insert(identity);
                    continue;
                }
                let _ = diagnostic_line(format!(
                    "mutator_chat_restored chat={identity} backend={} messages={}\n",
                    log.header.agent.diagnostic_backend(),
                    log.messages.len()
                ));
                let mut entry = shared_entry_from_log(store, log);
                let shared = &mut entry.shared;
                let entry_tail = shared
                    .tail
                    .pending
                    .capacity()
                    .saturating_add(shared.activity_tail.retained_pending_bytes());
                if tail_retained.saturating_add(entry_tail) > MAX_RETAINED_SHARED_TAIL_BYTES {
                    shared.tail.defer_pending();
                    shared.activity_tail.defer_pending();
                }
                tail_retained = tail_retained.saturating_add(
                    shared
                        .tail
                        .pending
                        .capacity()
                        .saturating_add(shared.activity_tail.retained_pending_bytes()),
                );
                entries.push(entry);
            }
            // Another window is mid-creation; the running store poll will
            // pick the chat up as soon as its identity line lands.
            Ok(None) => {}
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_chat_log_unreadable path={} reason={}\n",
                    path.display(),
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
                unreadable.insert(identity);
            }
        }
    }
    sort_chats_by_creation(&mut entries);
    // Creation order is only the ground the arranged one is laid on: a chat
    // the user dragged somewhere lists where they put it, and the chats that
    // were never moved keep the creation order behind them.
    arrange_chats(&mut entries);
    Ok((entries, unreadable))
}

/// Establishes a deterministic default order across windows before applying user placement, because
/// directory iteration order is arbitrary and differs per window.
pub(crate) fn sort_chats_by_creation(chats: &mut [ChatEntry]) {
    chats.sort_by(|left, right| {
        let created = |entry: &ChatEntry| {
            let shared = &entry.shared;
            shared.created_unix_ms
        };
        created(left)
            .cmp(&created(right))
            .then_with(|| left.identity().cmp(right.identity()))
    });
}

/// Sorts user-placed chats before unplaced ones (`u32::MAX`); must remain a stable total order so
/// unplaced chats keep creation order and transient duplicate places from racing windows do not
/// swap on every poll.
pub(crate) fn sort_chats_by_stored_place(chats: &mut [ChatEntry]) {
    chats.sort_by_key(|entry| entry.chat.order.unwrap_or(u32::MAX));
}

pub(crate) fn arrange_chats(chats: &mut Vec<ChatEntry>) {
    sort_chats_by_stored_place(chats);
    let mut unlisted = split_off_unlisted_chats(chats);
    gather_listed_chats(chats, &unlisted);
    gather_chat_groups(&mut unlisted);
    gather_chat_trees(&mut unlisted, chats);
    chats.append(&mut unlisted);
}

/// Gathers working chats by group then coordinator tree, keeping unlisted (archived/deleting) chats
/// split off so their frozen `order` values never pull working siblings or children; trees run
/// after groups so a coordinator fan-out stays grouped with each coordinator's subtree below it.
pub(crate) fn gather_chat_blocks(chats: &mut Vec<ChatEntry>) {
    let mut unlisted = split_off_unlisted_chats(chats);
    gather_listed_chats(chats, &unlisted);
    chats.append(&mut unlisted);
}

fn gather_listed_chats(listed: &mut Vec<ChatEntry>, unlisted: &[ChatEntry]) {
    gather_chat_groups(listed);
    gather_chat_trees(listed, unlisted);
}

pub(crate) fn unlisted_chat(entry: &ChatEntry) -> bool {
    entry.chat.archived || entry.chat.deleting
}

fn split_off_unlisted_chats(chats: &mut Vec<ChatEntry>) -> Vec<ChatEntry> {
    let first = chats.iter().position(unlisted_chat).unwrap_or(chats.len());
    if chats[first..].iter().all(unlisted_chat) {
        return chats.split_off(first);
    }
    let (listed, unlisted): (Vec<ChatEntry>, Vec<ChatEntry>) =
        chats.drain(..).partition(|entry| !unlisted_chat(entry));
    *chats = listed;
    unlisted
}

/// Nests each coordinator's subtree beneath it; follows ancestry through `elsewhere`
/// (archived/unlisted chats) so a working chat with an archived parent still nests under its live
/// ancestor.
pub(crate) fn gather_chat_trees(chats: &mut Vec<ChatEntry>, elsewhere: &[ChatEntry]) {
    let order = {
        let tree: Vec<TreeChat<'_>> = chats.iter().map(TreeChat::of).collect();
        let elsewhere: Vec<TreeChat<'_>> = elsewhere.iter().map(TreeChat::of).collect();
        tree_gathering_order_through(&tree, &elsewhere)
    };
    if order.iter().enumerate().all(|(to, &from)| to == from) {
        return;
    }
    let mut taken: Vec<Option<ChatEntry>> = chats.drain(..).map(Some).collect();
    for from in order {
        if let Some(entry) = taken.get_mut(from).and_then(Option::take) {
            chats.push(entry);
        }
    }
    // As for a fan-out: a permutation names every chat once, and whatever
    // were ever left over is kept rather than lost.
    chats.extend(taken.into_iter().flatten());
}

pub(crate) fn chat_tree_depths(chats: &[ChatEntry]) -> Vec<usize> {
    let tree: Vec<TreeChat<'_>> = chats.iter().map(TreeChat::of).collect();
    arranged_chat_depths(&tree)
}

pub(crate) fn chat_group_keys(chats: &[ChatEntry]) -> Vec<Option<&str>> {
    chats
        .iter()
        .map(|entry| entry.chat.group.as_deref())
        .collect()
}

/// Re-gathers fan-out groups into unbroken blocks at their first member's position, because tail
/// creation, partial cross-window discovery, and mid-block drag targets can split them without
/// intending to.
pub(crate) fn gather_chat_groups(chats: &mut Vec<ChatEntry>) {
    let order = group_gathering_order(&chat_group_keys(chats));
    if order.iter().enumerate().all(|(to, &from)| to == from) {
        return;
    }
    let mut taken: Vec<Option<ChatEntry>> = chats.drain(..).map(Some).collect();
    for from in order {
        if let Some(entry) = taken.get_mut(from).and_then(Option::take) {
            chats.push(entry);
        }
    }
    // Defensive fallback: keep any leftover `taken` entries so a bad permutation can never drop a
    // chat.
    chats.extend(taken.into_iter().flatten());
}

/// Returns a `new_pos -> old_pos` permutation gathering each group after its first seen member
/// while preserving relative order within each group and leaving already-gathered lists unchanged.
pub(crate) fn group_gathering_order(groups: &[Option<&str>]) -> Vec<usize> {
    let mut first_place: BTreeMap<&str, usize> = BTreeMap::new();
    let blocks: Vec<usize> = groups
        .iter()
        .enumerate()
        .map(|(index, &group)| match group {
            None => index,
            Some(group) => *first_place.entry(group).or_insert(index),
        })
        .collect();
    let mut order: Vec<usize> = (0..groups.len()).collect();
    order.sort_by_key(|&index| blocks[index]);
    order
}

/// Returns the contiguous range for dragging `index`'s fan-out; derives size from the listed run
/// rather than recorded group size so archived, deleting, or undiscovered members are excluded.
pub(crate) fn group_block(groups: &[Option<&str>], index: usize) -> Range<usize> {
    let Some(&Some(group)) = groups.get(index) else {
        return index..index.saturating_add(1).min(groups.len());
    };
    let mut start = index;
    while start > 0 && groups[start - 1] == Some(group) {
        start -= 1;
    }
    let mut end = index.saturating_add(1);
    while end < groups.len() && groups[end] == Some(group) {
        end += 1;
    }
    start..end
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ListedDescent<'a> {
    pub(crate) identity: &'a str,
    pub(crate) spawned_by: Option<&'a str>,
    pub(crate) group: Option<&'a str>,
    /// Whether the working list shows the chat. An archived or departing
    /// chat keeps its place in the arrangement without being seen in it.
    pub(crate) shown: bool,
}

/// Finds the one-time insertion index for newly prepared chats right after `parent`'s fan-out and
/// existing shown descendants (skipping unshown rows, before trailing ones); returns `None` if
/// `parent` is unshown so they append at the end.
pub(crate) fn below_the_descent_of(rows: &[ListedDescent<'_>], parent: &str) -> Option<usize> {
    let at = rows
        .iter()
        .position(|row| row.identity == parent && row.shown)?;
    let spawned_by: BTreeMap<&str, &str> = rows
        .iter()
        .filter_map(|row| Some((row.identity, row.spawned_by?)))
        .collect();
    // Bounded by the list, so a malformed marker that names a chat's own
    // descendant cannot hold the walk up the line forever.
    let descends = |identity: &str| {
        let mut current = identity;
        for _ in 0..rows.len() {
            match spawned_by.get(current) {
                Some(&up) if up == parent => return true,
                Some(&up) => current = up,
                None => return false,
            }
        }
        false
    };
    let groups: Vec<Option<&str>> = rows.iter().map(|row| row.group).collect();
    let mut cursor = group_block(&groups, at).end;
    let mut place = cursor;
    while let Some(row) = rows.get(cursor) {
        if !row.shown {
            cursor += 1;
            continue;
        }
        if !descends(row.identity) {
            break;
        }
        cursor = group_block(&groups, cursor).end;
        place = cursor;
    }
    Some(place)
}

/// Moves `items[from..from + len]` so its first item lands at `to` (no-op if out of bounds).
pub(crate) fn move_range_in_list<T>(items: &mut [T], from: usize, len: usize, to: usize) {
    if len == 0
        || to == from
        || from.saturating_add(len) > items.len()
        || to.saturating_add(len) > items.len()
    {
        return;
    }
    // Touch only the block and the rows it passes. Removing and reinserting
    // it shifts the entire tail twice, even for a one-row drag near the top
    // of a long roster, whose ChatEntries hold substantial frontend state.
    if to < from {
        items[to..from + len].rotate_right(len);
    } else {
        items[from..to + len].rotate_left(len);
    }
}

/// Maps visible sidebar `row` to the underlying list index where `block` lands so `row` listed
/// chats precede its first listed member (preserving any hidden/archived chats carried in `block`).
pub(crate) fn chat_block_destination(listed: &[bool], block: Range<usize>, row: usize) -> usize {
    let mut shown = 0;
    let mut kept = 0;
    for (index, is_listed) in listed.iter().enumerate() {
        if block.contains(&index) {
            continue;
        }
        if shown == row {
            return kept;
        }
        if *is_listed {
            shown += 1;
        }
        kept += 1;
    }
    kept
}

pub(crate) fn spawn_frontend_guardian_operation_pump(
    guardian: Arc<GuardianHostClient>,
    store: ChatStore,
    requests: Receiver<FrontendGuardianOperationRequest>,
    results: SyncSender<FrontendGuardianOperationResult>,
) -> Result<()> {
    thread::Builder::new()
        .name("mutator-guardian-operations".to_owned())
        .spawn(move || {
            while let Ok(request) = requests.recv() {
                // Single worker and single guardian thread serialize all chat starts/recoveries, so
                // queue wait (`queued`) is measured separately from host start time.
                let queued = seeddesk_core::clock::measured_since(request.admitted_at);
                let operation = request.operation;
                let admitted_at = request.admitted_at;
                let (restarted, descriptor) = match &operation {
                    FrontendGuardianOperation::Start { purpose, .. } => (
                        false,
                        if *purpose == FrontendHostStartPurpose::NewChat {
                            guardian.spawn_new(&request.identity)
                        } else {
                            guardian
                                .spawn_existing(&request.identity, purpose.defers_the_provider())
                        },
                    ),
                    FrontendGuardianOperation::Recover {
                        expected_owner_socket_name,
                    } => match guardian.locate(&request.identity) {
                        Ok(descriptor) => (false, Ok(descriptor)),
                        Err(locate_error) => match guardian
                            .recover_existing(&request.identity, expected_owner_socket_name)
                        {
                            Ok(descriptor) => (true, Ok(descriptor)),
                            Err(spawn_error) => (
                                true,
                                Err(spawn_error.context(format!(
                                    "locate the retained chat host first: {locate_error:#}"
                                ))),
                            ),
                        },
                    },
                };
                // If the durable owner record switched sockets while recovery was in flight, treat
                // the mismatch as stale rather than a lost chat.
                let mut stale = false;
                let descriptor = descriptor.and_then(|descriptor| {
                    let owner = store
                        .read_owner_record(&request.identity)?
                        .context("the recovered chat has no durable owner record")?;
                    ensure!(owner.active, "the recovered chat was durably stopped");
                    if let FrontendGuardianOperation::Recover {
                        expected_owner_socket_name,
                    } = &operation
                    {
                        if !restarted
                            && owner.host.ipc_socket_name != expected_owner_socket_name.as_str()
                        {
                            stale = true;
                            bail!("the existing host changed before frontend recovery");
                        }
                    }
                    if owner.host != descriptor {
                        return Err(crate::GuardianRequestError::new(
                            crate::GuardianRequestFailure::OwnerRecord,
                            "the guardian descriptor does not match the durable host endpoint",
                        )
                        .into());
                    }
                    Ok(descriptor)
                });
                // A retiring host marks itself inactive before exiting cleanly; treat guardian
                // refusal as stale unless the owner record still names the expected socket active.
                if let FrontendGuardianOperation::Recover {
                    expected_owner_socket_name,
                } = &operation
                {
                    if descriptor.is_err()
                        && store
                            .read_owner_record(&request.identity)
                            .is_ok_and(|owner| {
                                owner.is_none_or(|owner| {
                                    !owner.active
                                        || owner.host.ipc_socket_name
                                            != expected_owner_socket_name.as_str()
                                })
                            })
                    {
                        stale = true;
                    }
                }
                if matches!(&operation, FrontendGuardianOperation::Start { .. }) {
                    let event = if descriptor.is_ok() {
                        "mutator_chat_startup_completed"
                    } else {
                        "mutator_chat_startup_failed"
                    };
                    let _ = diagnostic_timing(format!(
                        "{event} chat={} elapsed_ms={} queue_ms={}\n",
                        request.identity,
                        elapsed_milliseconds(admitted_at),
                        queued.as_millis()
                    ));
                }
                if results
                    .send(FrontendGuardianOperationResult {
                        identity: request.identity,
                        operation,
                        admitted_at,
                        restarted,
                        stale,
                        descriptor,
                    })
                    .is_err()
                {
                    return;
                }
            }
        })
        .map(|_| ())
        .context("start bounded frontend guardian-operation pump")
}

/// Aggregates archived chats per catalog traversal into a single summary line because per-chat
/// journal records on open crowded everything else out of bounded journal snapshots.
#[derive(Debug, Default)]
pub(crate) struct ChatCatalogPass {
    reported_first: bool,
    first_started: Option<Instant>,
    /// Tracks when all in-use chats are adopted; discovery yields them before archived chats, so
    /// the first archived chat (or pass end) marks completion.
    in_use_reported: bool,
    /// How many archived chats the store's listing found, shown as the
    /// archive's size until the first traversal has adopted them.
    listed_archived: Option<usize>,
    adopted: usize,
    archived: usize,
    without_workspace: usize,
    backends: BTreeMap<&'static str, usize>,
}

impl ChatCatalogPass {
    pub(crate) fn sliced(&mut self, listed_archived: Option<usize>) {
        if self.reported_first {
            return;
        }
        self.first_started
            .get_or_insert_with(seeddesk_core::clock::measurement);
        if listed_archived.is_some() {
            self.listed_archived = listed_archived;
        }
    }

    pub(crate) fn finished_once(&self) -> bool {
        self.reported_first
    }

    pub(crate) fn archive_arriving(&self) -> Option<usize> {
        self.listed_archived.filter(|_| !self.reported_first)
    }

    pub(crate) fn adopted(
        &mut self,
        backend: &'static str,
        archived: bool,
        workspace_present: bool,
    ) -> Option<String> {
        let in_use = (archived && !self.reported_first)
            .then(|| self.in_use_listed())
            .flatten();
        self.adopted += 1;
        self.archived += usize::from(archived);
        self.without_workspace += usize::from(!workspace_present);
        *self.backends.entry(backend).or_default() += 1;
        in_use
    }

    fn in_use_listed(&mut self) -> Option<String> {
        if std::mem::replace(&mut self.in_use_reported, true) {
            return None;
        }
        Some(format!(
            "mutator_chat_catalog_in_use_listed chats={} elapsed_ms={}\n",
            self.adopted - self.archived,
            self.elapsed_ms()
        ))
    }

    fn elapsed_ms(&self) -> u128 {
        self.first_started.map_or(0, |started| {
            seeddesk_core::clock::measured_since(started).as_millis()
        })
    }

    /// Close one traversal, answering the lines that summarize it: always
    /// for a window's first, and afterwards only when it adopted an archived
    /// chat that no line of its own named.
    pub(crate) fn finish(&mut self, listed: usize) -> Option<String> {
        let first = !self.reported_first;
        let in_use = if first { self.in_use_listed() } else { None };
        let elapsed = self.elapsed_ms();
        let pass = std::mem::take(self);
        self.reported_first = true;
        if !first && pass.archived == 0 {
            return None;
        }
        let backends = if pass.backends.is_empty() {
            "none".to_owned()
        } else {
            pass.backends
                .iter()
                .map(|(backend, chats)| format!("{backend}:{chats}"))
                .collect::<Vec<_>>()
                .join(",")
        };
        let timing = if first {
            format!(" elapsed_ms={elapsed}")
        } else {
            String::new()
        };
        Some(format!(
            "{}mutator_chat_catalog_scanned first={first} chats={listed} adopted={} archived={} without_workspace={} backends={backends}{timing}\n",
            in_use.unwrap_or_default(),
            pass.adopted, pass.archived, pass.without_workspace
        ))
    }
}

/// The production worker path, also exercised by the headless window tests.
pub(crate) fn execute_frontend_host_operation(
    store: &ChatStore,
    request: FrontendHostOperationRequest,
) -> FrontendHostOperationResult {
    let submission_current = if matches!(request.command, ChatHostWireCommand::Submit { .. }) {
        store.read_owner_record(&request.identity).map(|owner| {
            let latest_stop = owner
                .and_then(|owner| owner.last_stop)
                .and_then(|stop| stop.explicit_request_id().map(str::to_owned));
            latest_stop == request.submission_stop_fence
        })
    } else {
        Ok(true)
    };
    let submission_current = submission_current.and_then(|current| {
        if current {
            match &request.command {
                ChatHostWireCommand::Submit { text, .. }
                | ChatHostWireCommand::Handover { text, .. }
                | ChatHostWireCommand::Instruction { text } => {
                    crate::attachments::publish_draft_attachments_in_text(store, text)?;
                }
                ChatHostWireCommand::QuestionReply {
                    answers: Some(answers),
                    ..
                } => {
                    for answer in answers {
                        crate::attachments::publish_draft_attachments_in_text(store, answer)?;
                    }
                }
                _ => {}
            }
        }
        Ok(current)
    });
    let (connect_unreachable, mut response) = match submission_current {
        Ok(true) => crate::host::wire::chat_host_round_trip_observed_with_takeover(
            store,
            &request.host,
            request.request_id.clone(),
            request.command.clone(),
            request.personal_takeover.clone(),
        ),
        Ok(false) => (
            false,
            Ok(crate::chat_host_error_response(
                Some(request.request_id.clone()),
                &request.host.guardian_epoch,
                0,
                "A later Stop cancelled this pending message. It was not sent again.",
            )),
        ),
        Err(error) => (
            true,
            Err(error.context("check the message’s Stop ordering before sending")),
        ),
    };
    if connect_unreachable && matches!(request.command, ChatHostWireCommand::Stop) {
        response = crate::host::stop::stop_absent_host(store, &request.host, &request.request_id)
            .map(|stopped| ChatHostWireResponse {
                version: crate::CHAT_HOST_PROTOCOL_VERSION,
                request_id: Some(request.request_id.clone()),
                guardian_epoch: request.host.guardian_epoch.clone(),
                revision: 0,
                ok: stopped,
                retryable: false,
                error: (!stopped).then(|| "This chat changed owners or was already stopped. The earlier Stop was not applied to its replacement.".to_owned()),
                payload: stopped.then(|| ChatHostWirePayload::Command {
                    outcome: "The previous host is gone; its pending work was cancelled.".to_owned(),
                    accepted: true,
                }),
            });
    }
    FrontendHostOperationResult {
        window_control_token: request.window_control_token,
        identity: request.identity,
        host: request.host,
        connect_unreachable,
        request_id: request.request_id,
        command: request.command,
        response,
    }
}
