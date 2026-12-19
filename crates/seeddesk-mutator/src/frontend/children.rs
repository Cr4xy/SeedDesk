//! Window-side coordinator child lifecycle (`crate::coordination`): hosts create/record children,
//! while windows send openings and archive completed/requested ones once idle. Any user message
//! sets `ChildSetting::taken_over`, blocking auto-start/archive until explicitly returned via row
//! menu.

use super::*;

/// What this window has already done for coordinators' children, so it
/// does each once rather than on every frame.
#[derive(Default)]
pub(crate) struct ChildFollower {
    /// Only terminal obligations are cached; Pending remains recoverable.
    started: BTreeSet<String>,
    starts: BTreeMap<String, crate::ChildStartObligation>,
    permits: BTreeSet<(String, String)>,
    retry_at: BTreeMap<String, Instant>,
    cancellations: BTreeMap<String, String>,
    /// In-flight or successful archives; failure releases this guard.
    archived: BTreeSet<String>,
    pub(super) archive_retries: BTreeMap<String, (Instant, Duration)>,
    pub(super) archive_refused: BTreeSet<String>,
    archive_errors: BTreeMap<String, String>,
    /// Children the person wrote into in this window. Their records say so
    /// once the write lands; until then, and should it fail, this window
    /// already leaves them to the person.
    taken_over: BTreeSet<String>,
}

impl ChildFollower {
    /// Whether the child's durable start record has released this exact
    /// waiting opening message to be sent.
    pub(super) fn permits_submission(&self, identity: &str, request_id: &str) -> bool {
        self.permits
            .iter()
            .any(|(chat, request)| chat == identity && request == request_id)
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        let now = seeddesk_core::clock::behaviour();
        self.retry_at
            .values()
            .copied()
            .chain(self.archive_retries.values().map(|(at, _)| *at))
            .filter(|at| *at > now)
            .min()
    }
}

impl Mutator {
    /// Updates `ChatEntry::auto_merge_in_effect` from locally held coordinator rows. Unloaded
    /// coordinators count as not merging so the window never presses without vouching for them; the
    /// host remains authoritative from the store.
    pub(crate) fn follow_auto_merge_holds(&mut self) {
        if !self.chats.has_retry_candidates() {
            return;
        }
        let changed: Vec<(usize, bool)> = self
            .chats
            .retry_candidate_indices()
            .into_iter()
            .filter_map(|index| {
                let entry = &self.chats[index];
                let held = entry.chat.auto_merge
                    && !crate::coordination::auto_merge_chain_in_effect(entry.identity(), |chat| {
                        let entry = &self.chats[self.chats.index_of(chat)?];
                        Some((entry.chat.auto_merge, entry.chat.child.clone()))
                    });
                (held != entry.shared.auto_merge_held).then_some((index, held))
            })
            .collect();
        for (index, held) in changed {
            self.chats[index].shared.auto_merge_held = held;
            self.frames.invalidate();
        }
    }

    pub(crate) fn follow_children(&mut self) {
        let cancellations: Vec<_> = self
            .child_follower
            .cancellations
            .iter()
            .map(|(chat, root)| (chat.clone(), root.clone()))
            .collect();
        for (identity, root) in cancellations {
            if self
                .child_follower
                .retry_at
                .get(&identity)
                .is_none_or(|at| seeddesk_core::clock::behaviour() >= *at)
            {
                if let Some(index) = self.chats.index_of(&identity) {
                    self.cancel_child_start(index, root);
                }
            }
        }
        let mut starts = Vec::new();
        let mut archives = Vec::new();
        for (index, entry) in self.chats.maintenance_entries() {
            let Some(child) = entry.chat.child.as_ref() else {
                continue;
            };
            let identity = entry.identity();
            if entry.chat.archived || entry.chat.deleting {
                continue;
            }
            if child.is_taken_over() || self.child_follower.taken_over.contains(identity) {
                continue;
            }
            if child.start_automatically
                && !child.archive_requested
                && !entry.chat.prepared.is_empty()
                && !entry.awaits_trusted_decision()
                && !matches!(
                    entry.shared.liveness,
                    SharedLiveness::PreparedChatPending { .. }
                )
                && entry.shared.pending_submission.is_none()
                && !self.child_follower.started.contains(identity)
                && self
                    .child_follower
                    .retry_at
                    .get(identity)
                    .is_none_or(|at| seeddesk_core::clock::behaviour() >= *at)
            {
                starts.push(identity.to_owned());
                continue;
            }
            let wanted = child.archive_requested
                || (child.integrated.is_some()
                    && !child.keep_after_integration
                    && !entry
                        .chat
                        .child_report
                        .as_ref()
                        .is_some_and(|report| report.interim));
            // A child is archived only between turns, and never while the
            // person has it open: archiving carries an open chat out of view.
            if wanted
                && !entry.agent_is_running()
                && entry.live_build_progress().is_none()
                && entry.live_flake_gate_run().is_none()
                && !entry.awaits_trusted_decision()
                && self.active_chat != Some(index)
                && !self.child_follower.archived.contains(identity)
                && !self.child_follower.archive_refused.contains(identity)
                && self
                    .child_follower
                    .archive_retries
                    .get(identity)
                    .is_none_or(|(at, _)| seeddesk_core::clock::behaviour() >= *at)
            {
                archives.push((index, if child.archive_requested {
                    "Archived at its coordinator's request."
                } else {
                    "Archived automatically after its reported work was integrated into its coordinator's branch."
                }));
            }
        }
        for identity in starts {
            self.claim_child_start(identity);
        }
        for (index, reason) in archives {
            let identity = self.chats[index].identity().to_owned();
            let _ = diagnostic_line(format!("mutator_child_chat_archived chat={identity}\n"));
            self.child_follower.archived.insert(identity);
            self.set_chat_archived_with_reason(index, true, Some(reason), true);
        }
    }

    pub(super) fn automatic_child_archive_failed(
        &mut self,
        identity: &str,
        error: &anyhow::Error,
        admission: bool,
    ) -> bool {
        self.child_follower.archived.remove(identity);
        let temporary = admission
            || error
                .chain()
                .find_map(|cause| cause.downcast_ref::<std::io::Error>())
                .is_some_and(|error| {
                    // Follow the decision's concrete transient conditions:
                    // Rust 1.99 split EIO and EMFILE/ENFILE out of Uncategorized.
                    // ENOLCK still identifies that non-public catch-all kind.
                    [libc::EIO, libc::EMFILE, libc::ENOLCK]
                        .map(|code| std::io::Error::from_raw_os_error(code).kind())
                        .contains(&error.kind())
                        || matches!(
                            error.kind(),
                            std::io::ErrorKind::StorageFull
                                | std::io::ErrorKind::QuotaExceeded
                                | std::io::ErrorKind::Interrupted
                                | std::io::ErrorKind::WouldBlock
                                | std::io::ErrorKind::TimedOut
                                | std::io::ErrorKind::ResourceBusy
                        )
                });
        if temporary {
            let delay = self
                .child_follower
                .archive_retries
                .get(identity)
                .map_or(Duration::from_secs(1), |(_, delay)| {
                    (*delay * 2).min(Duration::from_secs(30))
                });
            self.child_follower.archive_retries.insert(
                identity.to_owned(),
                (seeddesk_core::clock::behaviour() + delay, delay),
            );
        } else {
            self.child_follower.archive_retries.remove(identity);
            self.child_follower
                .archive_refused
                .insert(identity.to_owned());
        }
        let reason = format!("{error:#}");
        if self.child_follower.archive_errors.get(identity) == Some(&reason) {
            false
        } else {
            self.child_follower
                .archive_errors
                .insert(identity.to_owned(), reason);
            true
        }
    }

    pub(super) fn automatic_child_archive_succeeded(&mut self, identity: &str) {
        self.child_follower.archive_retries.remove(identity);
        self.child_follower.archive_errors.remove(identity);
    }

    /// Marks a child as taken over in this window immediately and persists it for others. Call only
    /// for direct user messages; coordinator openings, coordinator messages, and Mutator
    /// instructions bypass this path.
    pub(super) fn note_person_wrote_to_child(&mut self, index: usize) {
        let entry = &mut self.chats[index];
        let identity = entry.identity().to_owned();
        let Some(child) = entry.chat.child.as_mut() else {
            return;
        };
        if child.is_taken_over() {
            return;
        }
        let at = now_unix_ms();
        child.taken_over = Some(at);
        child.returned = None;
        entry.chat.bump_sidecar_revision();
        self.child_follower.taken_over.insert(identity.clone());
        let _ = diagnostic_line(format!("mutator_child_chat_taken_over chat={identity}\n"));
        let store = self.chat_store.clone();
        let target = identity.clone();
        let queued = self.filesystem(
            format!("child-control:{identity}"),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Recording that this chat is yours…"),
            move || store.take_over_child(&target, at),
            move |window, result| {
                window.finish_child_control(&identity, result, at,
                    "Could not record that this chat is yours now, so another Mutator window may still archive it for the chat that started it");
            },
        );
        self.disk_error(queued);
        self.frames.invalidate();
    }

    /// Only this explicit person action releases a child back to its coordinator.
    pub(super) fn return_child_to_coordinator(&mut self, index: usize) {
        let entry = &mut self.chats[index];
        let identity = entry.identity().to_owned();
        let Some(child) = entry.chat.child.as_mut() else {
            return;
        };
        let Some(taken_at) = child.taken_over.take() else {
            return;
        };
        let at = now_unix_ms();
        child.returned = Some(at);
        child.takeover_told = false;
        entry.chat.bump_sidecar_revision();
        // Follow no automatic start or archive until the return is durable.
        self.child_follower.taken_over.insert(identity.clone());
        let store = self.chat_store.clone();
        let target = identity.clone();
        let queued = self.filesystem(
            format!("child-control:{identity}"),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Giving this chat back to its coordinator…"),
            move || store.return_child_to_coordinator(&target, at),
            move |window, result| {
                window.finish_child_control(
                    &identity,
                    result,
                    taken_at,
                    "Could not give this chat back to its coordinator; its saved state is uncertain",
                );
            },
        );
        if let Err(error) = queued {
            self.chats[index].chat.child.as_mut().unwrap().taken_over = Some(taken_at);
            self.report_chat_failure(
                index,
                format!(
                    "Could not give this chat back to its coordinator; its saved state is uncertain: {error:#}"
                ),
            );
        }
        self.frames.invalidate();
    }

    fn finish_child_control(
        &mut self,
        identity: &str,
        result: Result<crate::ChildSetting>,
        taken_at: u64,
        failure: &str,
    ) {
        let Some(index) = self.chats.index_of(identity) else {
            return;
        };
        // Disk transactions are ordered. A later press or message owns the
        // projection while its write is pending, even if this callback is late.
        let superseded = self
            .workers
            .filesystem
            .pending(&format!("child-control:{identity}"));
        match result {
            Ok(setting) if !superseded => {
                self.chats[index].chat.child = Some(setting);
                // The durable record now guards the child in every window;
                // a permanent local mark would ignore another window's return.
                self.child_follower.taken_over.remove(identity);
                self.chats[index].chat.bump_sidecar_revision();
            }
            Ok(_) => {}
            Err(error) => {
                if !superseded {
                    if let Some(child) = self.chats[index].chat.child.as_mut() {
                        child.taken_over = Some(taken_at);
                    }
                    self.chats[index].chat.bump_sidecar_revision();
                }
                self.report_chat_failure(index, format!("{failure}: {error:#}"));
            }
        }
        self.frames.invalidate();
    }

    /// Read and fence the same obligation on every recovery attempt.
    fn claim_child_start(&mut self, identity: String) {
        let Some(index) = self.chats.index_of(&identity) else {
            return;
        };
        self.read_child_start_for_resume(index, None);
    }

    fn child_resume_allowed(&self, index: usize) -> bool {
        let entry = &self.chats[index];
        !entry.chat.archived
            && !entry.chat.deleting
            && entry.chat.child.as_ref().is_some_and(|child| {
                child.start_automatically && !child.archive_requested && !child.is_taken_over()
            })
            && !self.child_follower.taken_over.contains(entry.identity())
            && !entry.awaits_trusted_decision()
            && !matches!(
                entry.shared.liveness,
                SharedLiveness::PreparedChatPending { .. }
            )
            && !entry.shared.stop_after_start
            && !entry
                .shared
                .pending_host_operations
                .contains_key(&FrontendHostOperationKind::Stop)
    }

    /// A fresh disk check is required for each exact host dispatch, including
    /// submissions restored from a checkpoint by another window.
    pub(super) fn guard_child_submission(&mut self, index: usize) -> bool {
        let Some(pending) = self.chats[index].shared.pending_submission.clone() else {
            return true;
        };
        let Some(root) = pending
            .opening
            .as_ref()
            .and_then(|opening| opening.child_start.as_ref())
        else {
            return true;
        };
        if !self.child_resume_allowed(index) {
            if !self.chats[index].awaits_trusted_decision()
                && !matches!(
                    self.chats[index].shared.liveness,
                    SharedLiveness::PreparedChatPending { .. }
                )
            {
                self.cancel_child_start(index, root.clone());
            }
            return false;
        }
        let key = (
            self.chats[index].identity().to_owned(),
            pending.request_id.clone(),
        );
        if self.child_follower.permits.remove(&key) {
            return true;
        }
        self.read_child_start_for_resume(index, Some(pending));
        false
    }

    fn read_child_start_for_resume(
        &mut self,
        index: usize,
        dispatch: Option<PendingSharedSubmission>,
    ) {
        let identity = self.chats[index].identity().to_owned();
        let key = format!("child-start:{identity}");
        if self.workers.filesystem.pending(&key)
            || self
                .child_follower
                .retry_at
                .get(&identity)
                .is_some_and(|at| seeddesk_core::clock::behaviour() < *at)
        {
            return;
        }
        let store = self.chat_store.clone();
        let target = identity.clone();
        let prepared = self.chats[index].chat.prepared.clone();
        let agent = self.chats[index].chat.agent;
        let already_received_input = self.chats[index].chat.has_agent_input_ever;
        let queued = self.filesystem(key, crate::frontend::filesystem::ProgressLabel::navigation("progress.Starting a coordinator's chat…"), move || -> Result<Option<crate::ChildStartClaim>> {
            if already_received_input && store.read_child_start(&target)?.is_none() { return Ok(None); }
            store.claim_child_start(&target, agent, &prepared).map(Some)
        }, move |window, result| {
            let Some(index) = window.chats.index_of(&identity) else { return; };
            match result {
                Err(error) => window.child_start_retry(&identity, &error),
                Ok(None | Some(crate::ChildStartClaim::Legacy)) => {
                    window.child_follower.started.insert(identity.clone());
                    let _ = diagnostic_line(format!("mutator_child_start_legacy chat={identity} matching_checkpoint={} manual_start_available=true\n", window.chats[index].shared.pending_submission.is_some()));
                }
                Ok(Some(crate::ChildStartClaim::Obligation(record))) => {
                    window.child_follower.starts.insert(identity.clone(), record.clone());
                    match record.state {
                        crate::ChildStartState::Cancelled => { window.child_follower.started.insert(identity); window.return_child_opening(index, &record.request_id); }
                        crate::ChildStartState::Settled => {
                            window.child_follower.started.insert(identity);
                            window.retire_settled_child_opening(index, &record);
                        }
                        crate::ChildStartState::Pending => {
                            if !window.child_resume_allowed(index) {
                                if !window.chats[index].awaits_trusted_decision() && !matches!(window.chats[index].shared.liveness, SharedLiveness::PreparedChatPending { .. }) { window.cancel_child_start(index, record.request_id); }
                                return;
                            }
                            if crate::child_opening_fingerprint(&window.chats[index].chat.prepared) != record.prepared_fingerprint { return; }
                            if let Some(pending) = dispatch {
                                let opening = pending.opening.as_ref().expect("child opening");
                                if opening.child_start.as_deref() == Some(&record.request_id)
                                    && record.submission_id(opening.sent) == pending.request_id
                                    && crate::child_opening_fingerprint(&opening.prepared) == record.prepared_fingerprint
                                    && window.chats[index].shared.pending_submission.as_ref() == Some(&pending) {
                                    window.child_follower.permits.insert((identity, pending.request_id));
                                }
                            } else if window.chats[index].shared.pending_submission.is_none() {
                                let outcome = window.start_prepared_conversation_for_child(index, Some(&record));
                                if outcome != PreparedStartAdmission::Admitted { window.child_follower.retry_at.insert(identity, seeddesk_core::clock::behaviour() + Duration::from_millis(250)); }
                            }
                        }
                    }
                }
            }
        });
        if let Err(error) = queued {
            self.child_start_retry(self.chats[index].identity().to_owned().as_str(), &error);
        }
    }

    fn child_start_retry(&mut self, identity: &str, error: &anyhow::Error) {
        self.child_follower.retry_at.insert(
            identity.to_owned(),
            seeddesk_core::clock::behaviour() + Duration::from_millis(250),
        );
        let _ = diagnostic_line(format!(
            "mutator_child_chat_start_deferred chat={identity} reason={}\n",
            serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
        ));
    }

    fn return_child_opening(&mut self, index: usize, root: &str) {
        let pending = self.chats[index]
            .shared
            .pending_submission
            .clone()
            .filter(|pending| {
                pending
                    .opening
                    .as_ref()
                    .is_some_and(|opening| opening.child_start.as_deref() == Some(root))
            });
        if let Some(pending) = pending {
            take_back_pending_submission(&mut self.chats[index], &pending);
            self.refresh_queued_projection(index);
        }
    }

    pub(super) fn cancel_child_start(&mut self, index: usize, root: String) {
        let identity = self.chats[index].identity().to_owned();
        self.child_follower
            .cancellations
            .insert(identity.clone(), root.clone());
        let key = format!("child-start-cancel:{identity}");
        if self.workers.filesystem.pending(&key) {
            return;
        }
        self.return_child_opening(index, &root);
        let store = self.chat_store.clone();
        let target = identity.clone();
        let retry_identity = identity.clone();
        let queued = self.filesystem(
            key,
            crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Recording the cancelled opening…",
            ),
            move || store.finish_child_start(&target, &root, crate::ChildStartState::Cancelled),
            move |window, result| match result {
                Ok(record) => {
                    window
                        .child_follower
                        .starts
                        .insert(identity.clone(), record);
                    window.child_follower.cancellations.remove(&identity);
                    window.child_follower.started.insert(identity);
                }
                Err(error) => window.child_start_retry(&identity, &error),
            },
        );
        if let Err(error) = queued {
            self.child_start_retry(&retry_identity, &error);
        }
    }

    fn retire_settled_child_opening(&mut self, index: usize, record: &crate::ChildStartObligation) {
        let matching_checkpoint = self.chats[index]
            .shared
            .pending_submission
            .as_ref()
            .and_then(|pending| pending.opening.as_ref())
            .is_some_and(|opening| {
                opening.child_start.as_deref() == Some(&record.request_id)
                    && crate::child_opening_fingerprint(&opening.prepared)
                        == record.prepared_fingerprint
            });
        if matching_checkpoint {
            // Settlement proves every piece was accepted. Returning the last
            // mixed piece here would alter the fingerprint and leave an
            // already accepted suffix standing as a fresh prepared opening.
            let shared = &mut self.chats[index].shared;
            shared.pending_submission = None;
            shared.pending_submission_in_flight = false;
            shared.pending_submission_retry.reset();
            self.refresh_queued_projection(index);
        }
        if crate::child_opening_fingerprint(&self.chats[index].chat.prepared)
            == record.prepared_fingerprint
        {
            self.chats[index].chat.prepared.clear();
            self.store_prepared_messages(index);
        }
    }

    /// Hold the final acknowledgement until its settlement is durable. A
    /// failed fence leaves the same checkpoint and UUID available to replay.
    pub(super) fn defer_child_start_settlement(
        &mut self,
        index: usize,
        pending: &PendingSharedSubmission,
        revision: u64,
    ) -> bool {
        let Some(opening) = &pending.opening else {
            return false;
        };
        let Some(root) = &opening.child_start else {
            return false;
        };
        if opening.sent + 1 < opening_messages(&opening.prepared, opening.mixed).len() {
            return false;
        }
        let identity = self.chats[index].identity().to_owned();
        let key = format!("child-start-settle:{identity}");
        if self.workers.filesystem.pending(&key) {
            return true;
        }
        let store = self.chat_store.clone();
        let target = identity.clone();
        let root = root.clone();
        let pending = pending.clone();
        let settle_root = root.clone();
        self.chats[index].shared.pending_submission_in_flight = true;
        let queued = self.filesystem(
            key,
            crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Saving the accepted opening…",
            ),
            move || {
                store.finish_child_start(&target, &settle_root, crate::ChildStartState::Settled)
            },
            move |window, result| {
                let Some(index) = window.chats.index_of(&identity) else {
                    return;
                };
                if window.chats[index].shared.pending_submission.as_ref() != Some(&pending) {
                    return;
                }
                window.chats[index].shared.pending_submission_in_flight = false;
                match result {
                    Ok(record) if record.state == crate::ChildStartState::Settled => {
                        window
                            .child_follower
                            .starts
                            .insert(identity.clone(), record);
                        window.child_follower.started.insert(identity);
                        window.apply_accepted_shared_submission(index, &pending, revision);
                    }
                    Ok(_) => window.return_child_opening(index, &root),
                    Err(error) => window.child_start_retry(&identity, &error),
                }
            },
        );
        if let Err(error) = queued {
            self.chats[index].shared.pending_submission_in_flight = false;
            self.child_start_retry(self.chats[index].identity().to_owned().as_str(), &error);
        }
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PreparedStartAdmission {
    Admitted,
    Deferred,
    Refused,
}
