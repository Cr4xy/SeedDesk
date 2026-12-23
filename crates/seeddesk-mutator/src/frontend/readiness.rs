//! Work scheduled by input, invalidations, completions, or an owned deadline.
use super::*;
use crate::events::store::{DirtyChats, StoreChanges, StoreWatch};
use smithay_client_toolkit::reexports::calloop::{generic::Generic, Interest, Mode, PostAction};

pub(super) struct FrontendReadiness {
    #[cfg(test)]
    pub(super) controller_reads: [usize; 3],
    pub(super) controls: Option<super::control_readiness::ControlWatches>,
    pub(super) workspace: super::control_readiness::WorkspaceReadiness,
    pub(super) held: super::held_lists::HeldLists,
    pub(super) hunt: bool,
    #[cfg(test)]
    pub(super) tail_reads: usize,
    #[cfg(test)]
    pub(super) model_passes: usize,
    pub(super) tails: DirtyChats,
    pub(super) sidecars: DirtyChats,
    pub(super) resync: Option<usize>,
    pub(super) catalog: bool,
    pub(super) store_requests: bool,
    pub(super) store_retry: Option<Instant>,
    pub(super) catalog_epoch: u64,
    pub(super) observation_epoch: u64,
    pub(super) notices: DirtyChats,
    pub(super) known: Arc<BTreeSet<String>>,
    pub(super) known_dirty: bool,
    pub(super) models: bool,
    /// The last turn painted before reconciling its changed models, so this
    /// one reconciles whatever it paints.
    pub(super) models_deferred: bool,
    pub(super) storage_dirty: bool,
    pub(super) storage_next: Option<Instant>,
    pub(super) generation_inputs: Option<Arc<(BTreeSet<String>, Vec<ChatWorkLocation>)>>,
    pub(super) generation_input_indices: Vec<usize>,
    pub(super) manager: bool,
    #[cfg(test)]
    pub(super) cleanup_admissions: usize,
    pub(super) cleanup_remaining: Option<usize>,
    pub(super) cleanup_retry: BTreeMap<String, Instant>,
    pub(super) retries: bool,
    pub(super) retry_next: Option<Instant>,
    pub(super) waits_next: Option<Instant>,
    pub(super) host_retry: BTreeMap<String, (Instant, u32)>,
    pub(super) window_labels_revision: u64,
    pub(super) child_exited: bool,
    pub(super) drafts: bool,
    /// What decided every waiting message's next step the last time the
    /// sending step ran. The sending step runs again in the first turn in
    /// which any of it differs, wherever the change came from.
    pub(super) submission_inputs: Vec<super::operations::SubmissionDispatchInputs>,
    /// The sending step stopped before it had looked at every chat, because
    /// the host lane was full; the next turn, which a reply freeing the lane
    /// brings, looks again.
    pub(super) submissions: bool,
    pub(super) external_deadline: Option<Instant>,
    pub(super) panels_next: Instant,
    pub(super) dialogs: bool,
    pub(super) usage: bool,
    pub(super) settings: bool,
    pub(super) templates: bool,
    #[cfg(test)]
    pub(super) host_polls: usize,
    #[cfg(test)]
    pub(super) shared_chat_polls: usize,
    #[cfg(test)]
    pub(super) storage_polls: usize,
    #[cfg(test)]
    pub(super) workspace_manager_polls: usize,
    /// Whether the compositor last said nobody can see this window.
    pub(super) suspended: bool,
}
impl Default for FrontendReadiness {
    fn default() -> Self {
        Self {
            #[cfg(test)]
            controller_reads: [0; 3],
            controls: None,
            workspace: super::control_readiness::WorkspaceReadiness::default(),
            held: super::held_lists::HeldLists::default(),
            hunt: true,
            #[cfg(test)]
            tail_reads: 0,
            #[cfg(test)]
            model_passes: 0,
            tails: DirtyChats::default(),
            sidecars: DirtyChats::default(),
            resync: Some(0),
            catalog: true,
            store_requests: false,
            store_retry: None,
            catalog_epoch: 1,
            observation_epoch: 0,
            notices: DirtyChats::default(),
            known: Arc::new(BTreeSet::new()),
            known_dirty: false,
            models: true,
            models_deferred: false,
            generation_inputs: None,
            generation_input_indices: Vec::new(),
            storage_dirty: true,
            storage_next: None,
            manager: true,
            #[cfg(test)]
            cleanup_admissions: 0,
            cleanup_remaining: None,
            cleanup_retry: BTreeMap::new(),
            retries: true,
            retry_next: None,
            waits_next: None,
            host_retry: BTreeMap::new(),
            window_labels_revision: 0,
            child_exited: false,
            drafts: true,
            submission_inputs: Vec::new(),
            submissions: false,
            external_deadline: None,
            panels_next: seeddesk_core::clock::behaviour(),
            dialogs: true,
            usage: true,
            settings: true,
            templates: true,
            #[cfg(test)]
            host_polls: 0,
            #[cfg(test)]
            shared_chat_polls: 0,
            #[cfg(test)]
            storage_polls: 0,
            #[cfg(test)]
            workspace_manager_polls: 0,
            suspended: false,
        }
    }
}

#[derive(Default)]
pub(super) struct RetryDue {
    pub(super) manager: bool,
    pub(super) shared: bool,
    pub(super) drafts: bool,
}

pub(super) fn connect(
    event_loop: &EventLoop<'static, Mutator>,
    store: ChatStore,
    usage: &UsageStore,
    templates: &ChatTemplateStore,
) -> Result<super::control_readiness::ControlWatches> {
    let controls = super::control_readiness::connect(event_loop, &store.shared_state_directory)?;
    // Subscribe before initial resync so changes arriving during snapshot are not missed.
    let changes = StoreWatch::new(store)?;
    event_loop
        .handle()
        .insert_source(
            Generic::new(changes, Interest::READ, Mode::Level),
            |_, source, mutator| {
                // SAFETY: StoreWatch retains its inotify fd while rearming paths.
                match unsafe { source.get_mut() }.take() {
                    Ok(changes) => mutator.note_store_changes(changes),
                    Err(error) => {
                        return Err(std::io::Error::other(format!(
                            "chat-store subscription failed: {error:#}"
                        )));
                    }
                }
                Ok(PostAction::Continue)
            },
        )
        .map_err(|error| anyhow::anyhow!("register chat-store readiness: {error}"))?;
    let mut usage_paths = vec![
        usage.snapshot_path(),
        usage.presentation_snapshot_path(),
        usage.codex_warning_path(),
    ];
    for provider in crate::AccountProvider::ALL {
        if let Ok(accounts) = crate::AccountsStore::discover(provider) {
            usage_paths.extend(accounts.observed_paths());
        }
    }
    let usage_changes = seeddesk_wait::Paths::new(usage_paths)?;
    event_loop
        .handle()
        .insert_source(
            Generic::new(usage_changes, Interest::READ, Mode::Level),
            |_, source, mutator| {
                // SAFETY: Paths changes watches, retaining its registered fd.
                if unsafe { source.get_mut() }.take()? {
                    mutator.readiness.usage = true;
                    mutator.next_usage_refresh = seeddesk_core::clock::behaviour();
                }
                Ok(PostAction::Continue)
            },
        )
        .map_err(|error| anyhow::anyhow!("register usage readiness: {error}"))?;
    let template_changes = seeddesk_wait::Paths::new([templates.observed_directory().to_owned()])?;
    event_loop
        .handle()
        .insert_source(
            Generic::new(template_changes, Interest::READ, Mode::Level),
            |_, source, mutator| {
                // SAFETY: rearming Paths retains the registered descriptor.
                if unsafe { source.get_mut() }.take()? {
                    mutator.readiness.templates = true;
                    mutator.next_template_poll = seeddesk_core::clock::behaviour();
                    mutator.readiness.dialogs = true;
                }
                Ok(PostAction::Continue)
            },
        )
        .map_err(|error| anyhow::anyhow!("register template readiness: {error}"))?;
    #[cfg(not(test))]
    event_loop
        .handle()
        .insert_source(
            Generic::new(
                crate::events::children::Children::new()?,
                Interest::READ,
                Mode::Level,
            ),
            |_, source, mutator| {
                source.clear()?;
                mutator.readiness.child_exited = true;
                Ok(PostAction::Continue)
            },
        )
        .map_err(|error| anyhow::anyhow!("register child readiness: {error}"))?;
    let wake = crate::events::subscribe()?;
    event_loop
        .handle()
        .insert_source(
            Generic::new(wake, Interest::READ, Mode::Level),
            |_, source, _| {
                source.clear()?;
                Ok(PostAction::Continue)
            },
        )
        .map_err(|error| anyhow::anyhow!("register worker readiness: {error}"))?;
    Ok(controls)
}

impl Mutator {
    /// Called after a model mutation, never as idle housekeeping. Keep the
    /// request until the bounded lane can take it; other chats remain isolated.
    pub(super) fn schedule_requested_host_probes(&mut self) {
        if self.chats.has_probe_requested() {
            for index in self.chats.probe_requested_indices() {
                if self.chats[index].shared.probe_requested {
                    self.chats[index].shared.probe_requested = false;
                    let identity = self.chats[index].identity().to_owned();
                    if !self.noticed_host_probes.contains(&identity) {
                        if self.noticed_host_probes.len() < MAX_QUEUED_CHAT_CHANGE_NOTICES {
                            self.noticed_host_probes.push_back(identity);
                        } else {
                            self.readiness.resync = Some(0);
                        }
                    }
                }
            }
        }
        if !self.noticed_host_probes.is_empty() {
            self.next_shared_poll = Some(seeddesk_core::clock::behaviour());
        }
    }

    pub(super) fn models_changed(&mut self) {
        if !self.readiness.cleanup_retry.is_empty() {
            // Pre-index archived identities to avoid quadratic per-keystroke scans.
            let archived: BTreeSet<&str> = self
                .chats
                .maintained()
                .filter(|entry| entry.chat.archived)
                .map(ChatEntry::identity)
                .collect();
            self.readiness
                .cleanup_retry
                .retain(|identity, _| archived.contains(identity.as_str()));
        }
        self.readiness.models = true;
        self.readiness.generation_inputs = None;
        self.readiness.manager = true;
        self.readiness.retries = true;
        self.readiness.dialogs = true;
    }
    pub(super) fn refresh_retry_deadlines(&mut self, now: Instant) -> RetryDue {
        let mut due = RetryDue::default();
        let mut deadlines = Vec::new();
        if self.chats.has_retry_candidates() {
            let wall = seeddesk_core::clock::wall_since_epoch();
            for index in self.chats.retry_candidate_indices() {
                let entry = &self.chats[index];
                let shared = &entry.shared;
                if let SharedLiveness::PublicationPending { next_retry, .. } = &shared.liveness {
                    if *next_retry <= now {
                        due.shared = true;
                    } else {
                        deadlines.push(*next_retry);
                    }
                }
                if shared.host.is_some() && entry.chat.archived && !shared.host_retirement_in_flight
                {
                    if shared.next_host_retirement <= now {
                        due.manager = true;
                    } else {
                        deadlines.push(shared.next_host_retirement);
                    }
                }
                if let Some(crate::ChatExcuse::Until(until)) = entry.chat.excuse {
                    let remaining = Duration::from_secs(until).saturating_sub(wall);
                    if remaining.is_zero() {
                        due.shared = true;
                    } else {
                        deadlines.push(now + remaining);
                    }
                }
                deadlines.extend(
                    shared
                        .pending_host_operations
                        .values()
                        .filter(|op| !op.in_flight)
                        .filter_map(|op| op.next_retry),
                );
                if shared.pending_submission.is_some() {
                    if !shared.pending_submission_in_flight {
                        if let Some(at) = shared.pending_submission_retry.next_attempt {
                            if at <= now {
                                due.shared = true;
                                due.drafts = true;
                            } else {
                                deadlines.push(at);
                            }
                        }
                    }
                    if let Some(warn_at) = shared.pending_submission_retry.warning_deadline() {
                        if warn_at <= now {
                            due.shared = true;
                        } else {
                            deadlines.push(warn_at);
                        }
                    }
                }
                deadlines.extend(
                    shared
                        .busy_decisions
                        .iter()
                        .filter_map(|retry| retry.deadline()),
                );
            }
        }
        for (identity, &(at, _)) in &self.readiness.host_retry {
            if at <= now {
                if self.noticed_host_probes.contains(identity) {
                    due.shared = true;
                }
            } else {
                deadlines.push(at);
            }
        }
        for retry in self.guardian_recovery_backoff.values() {
            if retry.next_attempt <= now {
                if !self.guardian_recovery_queue.is_empty() {
                    due.shared = true;
                }
            } else {
                deadlines.push(retry.next_attempt);
            }
        }
        self.readiness.retry_next = deadlines.into_iter().filter(|next| *next > now).min();
        due
    }

    pub(super) fn note_store_changes(&mut self, changes: StoreChanges) {
        if changes.chats.is_empty() && !changes.resync && !changes.catalog && !changes.settings {
            return;
        }
        self.readiness.store_retry = None;
        if changes.catalog {
            self.readiness.catalog = true;
            self.readiness.catalog_epoch = self.readiness.catalog_epoch.wrapping_add(1);
        }
        if changes.resync {
            self.readiness.store_requests = true;
            self.readiness.catalog_epoch = self.readiness.catalog_epoch.wrapping_add(1);
            self.readiness.resync = Some(0);
            self.readiness.catalog = true;
        }
        for identity in changes.chats {
            let metadata_changed =
                changes.metadata.contains(&identity) || !self.readiness.known.contains(&identity);
            if !self.readiness.known.contains(&identity) {
                self.readiness.catalog = true;
                self.readiness.catalog_epoch = self.readiness.catalog_epoch.wrapping_add(1);
                self.await_chat(identity.clone());
            }
            self.readiness.tails.insert(identity.clone());
            if !metadata_changed {
                continue;
            }
            if self
                .flake_hunt_view
                .as_ref()
                .is_some_and(|view| view.chats.contains_key(&identity))
            {
                self.invalidate_hunt_input();
            }
            self.forget_settled_workspace_cleanup(&identity);
            self.readiness.host_retry.remove(&identity);
            self.readiness.storage_dirty = true;
            if let Some(entry) = self.chats.by_identity_mut(&identity) {
                // Use resume() rather than refresh_now() so frequent notices do not restart
                // in-flight storage walks.
                entry.shared.storage.resume();
            }
            self.readiness.notices.insert(identity.clone());
            self.readiness.sidecars.insert(identity.clone());
            if self.noticed_host_probes.len() < super::limits::MAX_QUEUED_HOST_PROBES
                && !self.noticed_host_probes.contains(&identity)
            {
                self.noticed_host_probes.push_back(identity);
            }
        }
        if changes.settings {
            self.readiness.store_requests = true;
            self.readiness.usage = true;
            self.readiness.settings = true;
            self.readiness.templates = true;
            self.models_changed();
            self.next_settings_poll = seeddesk_core::clock::behaviour();
            self.next_template_poll = seeddesk_core::clock::behaviour();
        }
        if self.readiness.tails.overflow || self.readiness.sidecars.overflow {
            self.readiness.resync = Some(0);
            self.readiness.tails.overflow = false;
            self.readiness.sidecars.overflow = false;
        }
        self.next_shared_poll = Some(seeddesk_core::clock::behaviour());
    }

    pub(super) fn schedule_resync_slice(&mut self) {
        let Some(start) = self.readiness.resync else {
            return;
        };
        let end = start
            .saturating_add(crate::MAX_SHARED_SIDECARS_PER_OBSERVATION)
            .min(self.chats.len());
        for entry in &self.chats[start.min(end)..end] {
            let identity = entry.identity().to_owned();
            self.readiness.sidecars.insert(identity.clone());
            self.readiness.tails.insert(identity.clone());
            if entry.shared.host.is_some() && !self.noticed_host_probes.contains(&identity) {
                self.noticed_host_probes.push_back(identity);
            }
        }
        self.readiness.resync = (end < self.chats.len()).then_some(end);
    }

    /// The shared state has bounded work ready, independently of the number
    /// of historical chats. No catalog is rebuilt to answer this question.
    pub(super) fn shared_work_ready(&self) -> bool {
        self.workers.chat_store_observation_receiver.is_ready()
            || self.workers.guardian_operation_receiver.is_ready()
            || !self.readiness.tails.is_empty()
            || self.shared_tail_reservation.is_some()
            || (self.workers.chat_store_observation_pending.is_none()
                && self
                    .readiness
                    .store_retry
                    .is_none_or(|at| seeddesk_core::clock::behaviour() >= at)
                && (self.readiness.catalog
                    || self.readiness.store_requests
                    || self.readiness.resync.is_some()
                    || !self.readiness.sidecars.is_empty()))
    }

    pub(super) fn host_poll_needed(&self, now: Instant) -> bool {
        self.workers.host_operation_receiver.is_ready()
            || (self.chats.has_controlled_windows()
                && self.chats.controlled_windows_revision()
                    != self.readiness.window_labels_revision)
            || self.readiness.retries
            || self.readiness.retry_next.is_some_and(|next| now >= next)
    }

    pub(super) fn requested_chat_selection_poll_needed(&self) -> bool {
        let Some((identity, deadline)) = &self.requested_chat_selection else {
            return false;
        };
        if matches!(self.pointer_drag, Some(DragTarget::ChatRow(_))) {
            return false;
        }
        super::polling::awaited_chat_now() >= *deadline
            || self.chats.by_identity(identity).is_some_and(|entry| {
                !matches!(
                    entry.shared.liveness,
                    SharedLiveness::PreparedChatPending { .. }
                )
            })
    }

    pub(super) fn guardian_recovery_poll_needed(&self, now: Instant) -> bool {
        !self.guardian_recovery_queue.is_empty()
            && self.guardian_recovery_queue.iter().any(|identity| {
                self.guardian_recovery_backoff
                    .get(identity)
                    .is_none_or(|state| now >= state.next_attempt)
            })
    }

    pub(super) fn vm_control_decisions_due(&self, now: Instant) -> bool {
        self.vm_control_decisions
            .iter()
            .any(|decision| now >= decision.pressed_at + VM_CONTROL_DECISION_HOLD)
    }

    pub(super) fn awaited_chats_poll_needed(&self, now: Instant) -> bool {
        if self.awaited_chats.is_empty()
            || matches!(self.pointer_drag, Some(DragTarget::ChatRow(_)))
        {
            return false;
        }
        let awaited_now = super::polling::awaited_chat_now();
        let any_expired_or_listed = self.awaited_chats.iter().any(|(identity, deadline)| {
            awaited_now >= *deadline
                || self.chats.by_identity(identity).is_some_and(|entry| {
                    !matches!(
                        entry.shared.liveness,
                        SharedLiveness::PreparedChatPending { .. }
                    )
                })
        });
        any_expired_or_listed
            || (self.workers.chat_store_observation_pending.is_none()
                && self.readiness.store_retry.is_none_or(|at| now >= at)
                && !self.awaited_chat_reads().is_empty())
    }

    pub(super) fn shared_chat_poll_needed(&self, now: Instant) -> bool {
        self.readiness.models
            || (self.readiness.retries && self.chats.has_probe_requested())
            || self.transcript_restore_poll_needed()
            || self.shared_work_ready()
            || self.requested_chat_selection_poll_needed()
            || self.guardian_recovery_poll_needed(now)
            || self.next_shared_poll.is_some_and(|next| now >= next)
            || self.vm_control_decisions_due(now)
            || self.awaited_chats_poll_needed(now)
            || self.attention_observation_due(false, now)
    }

    pub(super) fn workspace_space_poll_needed(&self, now: Instant) -> bool {
        self.workers.workspace_space.is_ready_or_due(now)
    }

    pub(super) fn chat_storage_poll_needed(&self, now: Instant) -> bool {
        self.readiness.storage_dirty
            || self.workers.chat_storage_receiver.is_ready()
            || self.chats.has_resting_active_storage()
            || (self.workers.chat_storage_pending.is_none()
                && self.workers.chat_storage_sender.is_some()
                && self.readiness.storage_next.is_some_and(|next| now >= next)
                && now >= self.next_chat_storage_schedule)
    }

    pub(super) fn workspaces_and_manager_poll_needed(&self, now: Instant) -> bool {
        self.window_control_ready_at
            .is_some_and(|deadline| now >= deadline)
            || self.workers.workspace_observation_receiver.is_ready()
            || self.workers.manager_storage.is_due(now)
            || self
                .workspace_cleanup_snapshot_hold
                .is_some_and(|at| now >= at)
            || (self.merge_manager_model.progress_refresh_needed()
                && now >= self.next_gate_progress_refresh)
            || self
                .merge_manager
                .lifecycle_poll_needed(now, self.readiness.child_exited)
            || self.merge_manager.feed.is_ready()
            || (!self.readiness.cleanup_retry.is_empty()
                && self.pending_workspace_cleanups.len() < MAX_WORKSPACE_CLEANUPS
                && self.readiness.cleanup_retry.values().any(|at| now >= *at))
            || self.readiness.manager
            || self.conflict_hand_back_driver.is_ready_or_due(now)
            || self.workers.restart_probe_receiver.is_ready()
            || (!self.workers.restart_probe.pending && now >= self.workers.restart_probe.next_check)
            || self.workers.active_generation_receiver.is_ready()
            || (!self.workers.active_generation.pending
                && now >= self.workers.active_generation.next_check)
            || self.workers.workspace_cleanup_receiver.is_ready()
            || self
                .workspace_observation_due()
                .is_some_and(|due| now >= due)
    }

    pub(super) fn workspace_panels_poll_needed(&self, now: Instant) -> bool {
        self.flake_hunt_poll_needed(now)
            || self.release_gate_poll_needed(now)
            || self.maintainer_mode_poll_needed()
            || self.test_jobs_poll_needed(now)
            || self.scheduler_feed_poll_needed()
            || self.servers_settings_poll_needed(now)
            || self.chat_search_poll_needed(now)
    }

    pub(super) fn next_dispatch_timeout(&self) -> Option<Duration> {
        let now = seeddesk_core::clock::behaviour();
        if self.exit
            || self.shared_work_ready()
            || self.workers.host_operation_receiver.is_ready()
            || self.readiness.retries
            || (self.chats.has_controlled_windows()
                && self.chats.controlled_windows_revision()
                    != self.readiness.window_labels_revision)
            || self.workers.workspace_space.is_ready()
            || self.readiness.storage_dirty
            || self.workers.chat_storage_receiver.is_ready()
            || self.chats.has_resting_active_storage()
            || self.workers.workspace_observation_receiver.is_ready()
            || self.workers.manager_storage.is_ready()
            || self
                .merge_manager
                .lifecycle_poll_needed(now, self.readiness.child_exited)
            || self.conflict_hand_back_driver.is_ready()
            || self.workers.restart_probe_receiver.is_ready()
            || self.workers.active_generation_receiver.is_ready()
            || self.workers.workspace_cleanup_receiver.is_ready()
            || self.scheduler_feed.is_ready()
            || self.flake_hunt_read_is_ready()
            || self.release_gate_read_is_ready()
            || self.servers_read.as_ref().is_some_and(Receiver::is_ready)
            || (self.chat_search.is_some()
                && !self.chat_search_waits()
                && self
                    .chat_search_index
                    .as_ref()
                    .is_some_and(|index| index.worker.is_ready()))
            || self.readiness.models
            || self.readiness.manager
            || (self.readiness.drafts
                && now >= self.next_draft_retry
                && !self.draft_checkpoint_pending)
            || self.frames.should_draw(!self.first_configure)
        {
            return Some(Duration::ZERO);
        }
        let mut deadlines = Vec::new();
        deadlines.extend(self.readiness.external_deadline);
        deadlines.extend(self.hunt_input_deadline());
        deadlines.extend(self.release_gate_deadline());
        deadlines.extend(self.hunt_presentation_deadline());
        deadlines.extend(self.readiness.retry_next);
        deadlines.extend(self.workers.manager_storage.deadline());
        deadlines.extend(self.conflict_hand_back_driver.deadline());
        if self.pending_workspace_cleanups.len() < MAX_WORKSPACE_CLEANUPS {
            deadlines.extend(self.readiness.cleanup_retry.values().copied());
        }
        deadlines.extend(self.workspace_cleanup_snapshot_hold);
        deadlines.extend(self.readiness.waits_next);
        deadlines.extend(self.review_pr_worker.deadline());
        deadlines.extend(self.next_shared_poll);
        deadlines.extend(self.readiness.store_retry);
        deadlines.extend(self.usage_wait_hosts.deadline());
        deadlines.extend(self.restart_notices.deadline());
        deadlines.extend(self.attention_silence_deadline());
        deadlines.extend(
            self.attention_settling
                .deadline(seeddesk_core::clock::behaviour()),
        );
        if self.readiness.usage && !self.workers.filesystem.pending("usage-read") {
            deadlines.push(self.next_usage_refresh);
        }
        deadlines.extend(self.next_usage_clock_refresh);
        if self.readiness.settings
            && !self.workers.filesystem.pending("settings")
            && !self.workers.filesystem.pending("settings-read")
        {
            deadlines.push(self.next_settings_poll);
        }
        if self.readiness.templates
            && !self.workers.filesystem.pending("template-read")
            && self.template_dialog.is_none()
            && self.template_message_save.is_none()
            && self.unsaved_template_messages.is_empty()
        {
            deadlines.push(self.next_template_poll);
        }
        deadlines.extend(
            self.vm_control_decisions
                .iter()
                .map(|decision| decision.pressed_at + VM_CONTROL_DECISION_HOLD)
                .filter(|deadline| *deadline > now),
        );
        if self.usage_polling == UsagePolling::Offering {
            deadlines.push(self.next_usage_claim);
        }
        if !self.workers.restart_probe.pending {
            deadlines.push(self.workers.restart_probe.next_check);
        }
        if !self.workers.active_generation.pending {
            deadlines.push(self.workers.active_generation.next_check);
        }
        deadlines.extend(self.workers.workspace_space.deadline());
        if self.workers.chat_storage_pending.is_none() && self.workers.chat_storage_sender.is_some()
        {
            deadlines.extend(
                self.readiness
                    .storage_next
                    .map(|next| next.max(self.next_chat_storage_schedule)),
            );
        }
        if self.restart_build_started.is_some() {
            deadlines.push(self.restart_build_next_tick);
        }
        deadlines.extend(self.question_presentation.deadline());
        deadlines.extend(self.chat_drag_scroll_deadline());
        if self.merge_manager.lifecycle_pending.is_none() {
            deadlines.extend(self.merge_manager.next_restart_at);
        }
        deadlines.extend(self.workspace_observation_due());
        if self.merge_manager_model.progress_refresh_needed() {
            deadlines.push(self.next_gate_progress_refresh);
        }
        if !self.workers.filesystem.pending("test-jobs-read") {
            deadlines.push(self.next_test_jobs_refresh);
        }
        if self.settings_open
            && self.settings.page == SettingsPage::Servers
            && self.servers_read.is_none()
            && self.settings.servers.edits_started == self.settings.servers.edits_finished
        {
            deadlines.push(self.next_servers_read);
        }
        if self.flake_hunt.is_some()
            && self
                .flake_hunt_view
                .as_ref()
                .is_some_and(|view| view.status.is_running())
        {
            deadlines.push(self.readiness.panels_next);
        }
        if self.readiness.drafts && !self.draft_checkpoint_pending {
            deadlines.push(self.next_draft_retry);
        }

        deadlines.extend(self.window_control_ready_at);
        deadlines.extend(self.chat_row_card.deadline());
        deadlines.extend(self.question_moved.borrow().next_deadline());
        deadlines.extend(self.screen_reader_deadline());
        deadlines.extend(self.workers.filesystem.deadline());
        if self.caret_field_open() && !self.readiness.suspended {
            let phase = crate::ui::paint::CARET_BLINK_PHASE;
            let elapsed = now.saturating_duration_since(self.caret_origin);
            let period = phase.as_nanos();
            let remainder = elapsed.as_nanos() % period;
            deadlines.push(now + Duration::from_nanos((period - remainder) as u64));
        }
        // No step of an animation can be drawn before the compositor takes the
        // frame it already has, or while it shows none. Its frame callback, or
        // the configure that ends the suspension, wakes the window instead.
        if !self.readiness.suspended && !self.frames.callback_pending() {
            deadlines.extend(self.next_animation_frame(now));
        }
        if let (Some(schedule), Some(held)) = (self.repeat_schedule, self.held_key.as_ref()) {
            deadlines.push(held.pressed + schedule.delay + schedule.interval * held.delivered);
        }
        if let Some(window) = self.vm_screen_window.as_ref() {
            if window.panel.in_flight.is_none() {
                deadlines.push(window.panel.next_request);
            }
        }
        deadlines
            .into_iter()
            .min()
            .map(|next| next.saturating_duration_since(now))
    }
}

impl Mutator {
    /// When the thinking indicator next asks the window to draw: immediately
    /// when starting, stopping, or already behind its step; at the next bounce
    /// step while the window paints the dots in view; and only on the
    /// [`super::polling::THINKING_WHOLE_FRAME`] cadence while the bubble is
    /// scrolled out of view.
    fn thinking_animation_deadline(&self, now: Instant) -> Option<Instant> {
        let step = self.thinking_indicator_step();
        if step != self.thinking_step {
            return Some(now);
        }
        let step = step?;
        let cycle_ms = crate::ui::paint::THINKING_CYCLE.as_millis();
        let steps = u128::from(crate::ui::paint::THINKING_CYCLE_STEPS);
        let next_step = u128::from(step).saturating_add(1);
        let next_ms = next_step.saturating_mul(cycle_ms).saturating_add(steps - 1) / steps;
        let next_step_at = self.thinking_origin
            + Duration::from_millis(u64::try_from(next_ms).unwrap_or(u64::MAX));
        if self.thinking_indicator_in_view() {
            return Some(next_step_at);
        }
        Some(match self.thinking_whole_frame_at {
            Some(at) => next_step_at.max(at + super::polling::THINKING_WHOLE_FRAME),
            None => next_step_at,
        })
    }

    pub(super) fn next_animation_frame(&self, now: Instant) -> Option<Instant> {
        let smooth = (crate::ui::skins::motion::owes_a_frame()
            || self.chat_reaction_playing()
            || self.settling_chat_drop.is_some())
        .then(|| now + Duration::from_micros(seeddesk_ui::appearance::motion::frame_micros()));
        let thinking = self.thinking_animation_deadline(now);
        match (smooth, thinking) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    pub(super) fn shared_chat_sidecar_queries(&mut self) -> Vec<ChatSidecarQuery> {
        let mut queries = Vec::new();
        for _ in 0..crate::MAX_NOTICED_SIDECARS_PER_OBSERVATION {
            let Some(identity) = self.readiness.sidecars.pop() else {
                break;
            };
            if let Some(index) = self.chats.index_of(&identity) {
                queries.push(self.chat_sidecar_query(index));
            }
        }
        queries
    }
}

impl Mutator {
    /// Defer full-roster reconciliation once per frame so typing paints first without starving
    /// under continuous redraws.
    pub(super) fn reconcile_after_frame(&mut self) -> bool {
        let defer = self.readiness.models
            && !self.readiness.models_deferred
            && self.frames.should_draw(!self.first_configure);
        self.readiness.models_deferred = defer;
        defer
    }

    pub(super) fn reconcile_changed_chat_models(&mut self) {
        if !std::mem::take(&mut self.readiness.models) {
            return;
        }
        #[cfg(test)]
        {
            self.readiness.model_passes += 1;
        }
        self.readiness.dialogs = true;
        self.usage_wait_hosts.invalidate();
        self.follow_waits();
        self.follow_questions();
        self.follow_children();
        self.follow_auto_merge_holds();
        self.follow_terminal_starts();
        self.follow_quarantine_starts();
        self.publish_queue_places();
        self.sync_broadcast_agent();
        self.settle_attention_and_publish(true);
        self.schedule_requested_host_probes();
        let now = seeddesk_core::clock::behaviour();
        self.readiness.waits_next = self
            .readiness
            .waits_next
            .into_iter()
            .chain(self.child_follower.deadline())
            .chain(self.terminal_start_follower.deadline())
            .chain(self.quarantine_starts.deadline())
            .chain(
                self.question_host_starts
                    .values()
                    .copied()
                    .filter(|at| *at > now),
            )
            .min();
    }
}
