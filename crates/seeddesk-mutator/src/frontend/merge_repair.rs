//! Drives unattended Merge Manager repairs in per-repair Mutator chats: binds chat, delivers
//! instructions, hands back gated commits or rotates models on rest, and auto-archives unless the
//! user posted.

use super::navigation::working_list_places;
use super::*;
use seeddesk_workflow::merge_manager_protocol::RepositoryWorktree;

/// How long a step this window took for a repair is given before the same
/// step is tried again: a chat being created, an instruction offered, a
/// commit handed back, an ended attempt reported.
pub(crate) const MERGE_REPAIR_STEP_HOLD: Duration = Duration::from_secs(30);

/// Non-durable per-window repair state; manager phase is authoritative and re-offering an
/// instruction on restart is idempotent.
#[derive(Debug, Default)]
pub(crate) struct MergeRepairDriver {
    operation_id: Option<String>,
    instruction_id: Option<String>,
    /// The chat host revision the instruction was taken at. A snapshot older
    /// than it describes the chat before it was handed the instruction.
    carried_revision: Option<u64>,
    next_offer: Option<Instant>,
    provider_refused_instruction: Option<String>,
    handed_back: Option<(String, Instant)>,
    ended_reported: Option<Instant>,
    creating: Option<Instant>,
    /// The worktrees this window last registered the repair's chat with, so
    /// each set the chat comes to have is registered once.
    registered: Option<Vec<RepositoryWorktree>>,
    /// When a set the manager refused may be registered again: the refusal
    /// says what to put right, and the chat may have done so by then.
    registration_retry: Option<Instant>,
    /// Finished repair chats archived by this window; user-restored chats stay open, while
    /// window-restored ones re-archive after the follow-up repair.
    archived: BTreeSet<String>,
}

impl MergeRepairDriver {
    pub(crate) fn follow(&mut self, operation_id: &str, instruction_id: Option<&str>) {
        if self.operation_id.as_deref() != Some(operation_id) {
            *self = Self {
                operation_id: Some(operation_id.to_owned()),
                archived: std::mem::take(&mut self.archived),
                ..Self::default()
            };
        }
        if self.instruction_id.as_deref() != instruction_id {
            self.instruction_id = instruction_id.map(ToOwned::to_owned);
            self.carried_revision = None;
            self.next_offer = None;
            self.provider_refused_instruction = None;
            self.handed_back = None;
            self.ended_reported = None;
        }
    }

    pub(crate) fn carried(&mut self, instruction_id: &str, revision: Option<u64>) {
        if self.instruction_id.as_deref() == Some(instruction_id) {
            self.carried_revision = Some(revision.unwrap_or(0));
        }
    }

    pub(crate) fn began_creating(&mut self, now: Instant) {
        self.creating = Some(now + MERGE_REPAIR_STEP_HOLD);
    }

    /// This window offered the instruction, or started the chat's host to
    /// take it, at `now`.
    pub(crate) fn offered(&mut self, now: Instant) {
        self.next_offer = Some(now + MERGE_REPAIR_STEP_HOLD);
    }

    pub(crate) fn handed_back(&mut self, head_oid: &str, now: Instant) {
        self.handed_back = Some((head_oid.to_owned(), now + MERGE_REPAIR_STEP_HOLD));
    }

    pub(crate) fn reported_end(&mut self, now: Instant) {
        self.ended_reported = Some(now + MERGE_REPAIR_STEP_HOLD);
    }

    pub(crate) fn registered(&mut self, worktrees: Vec<RepositoryWorktree>) {
        self.registered = Some(worktrees);
    }

    pub(crate) fn registration_refused(&mut self, now: Instant) {
        self.registered = None;
        self.registration_retry = Some(now + MERGE_REPAIR_STEP_HOLD);
    }

    pub(crate) fn creation_due(&self, now: Instant) -> bool {
        Self::due(self.creating, now)
    }

    fn due(at: Option<Instant>, now: Instant) -> bool {
        at.is_none_or(|at| now >= at)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RepairChatView {
    pub(crate) host_running: bool,
    pub(crate) revision: u64,
    /// True when no turn, background task, queued message, or gate is running; includes provider
    /// usage-limit stops since repairs do not wait for quota resets.
    pub(crate) at_rest: bool,
    /// The chat's own gate accepted its clean `HEAD`, so it offers that
    /// commit to the repair.
    pub(crate) offers_hand_back: bool,
    pub(crate) head_oid: String,
    /// The worktrees the chat has opened in asset repositories, as its record
    /// names them.
    pub(crate) app_worktrees: Vec<RepositoryWorktree>,
}

/// Usage-limit stops count as at rest; pending host worktree inspection does not, avoiding a race
/// where a gated commit is misreported as ended before its offer publishes.
pub(crate) fn chat_is_at_rest(entry: &ChatEntry) -> bool {
    let shared = &entry.shared;
    let flake_gate_running = shared
        .flake_gate
        .as_ref()
        .is_some_and(|flake| flake.running.is_some());
    !shared.provider_parked
        && !flake_gate_running
        && shared.authoritative_gate_progress.is_none()
        && !entry.turn_outcome_is_settling()
        && (shared.host_retirement_safe || entry.chat.status.waits_for_provider())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MergeRepairStep {
    Wait,
    /// Create a chat at the repair's base and bind it to the repair.
    CreateChat,
    StartHost,
    Carry(MergeRepairInstruction),
    /// Hand the chat's gated commit back to the repair.
    HandBack {
        head_oid: String,
    },
    /// Tell the manager the instruction's model came to rest without a
    /// result, so the next model takes over.
    ReportEnded {
        instruction_id: String,
    },
}

/// Decide the next step for `phase`, given the chat bound to it — `None`
/// when no chat is bound or the bound one is not listed here — and whether
/// the bound chat's worktree still exists.
pub(crate) fn next_merge_repair_step(
    phase: &MergeRepairPhase,
    chat: Option<&RepairChatView>,
    bound_worktree_exists: bool,
    driver: &MergeRepairDriver,
    now: Instant,
) -> MergeRepairStep {
    let Some(chat) = chat else {
        // An unbound repair needs a chat. So does one whose chat is gone —
        // the person deleted it — which the manager lets a new chat replace;
        // a bound chat merely not listed yet is waited for.
        let needs_chat = phase.repair_chat.is_none() || !bound_worktree_exists;
        return if needs_chat && MergeRepairDriver::due(driver.creating, now) {
            MergeRepairStep::CreateChat
        } else {
            MergeRepairStep::Wait
        };
    };
    let Some(instruction) = &phase.instruction else {
        return MergeRepairStep::Wait;
    };
    if driver.provider_refused_instruction.as_deref() == Some(instruction.instruction_id.as_str()) {
        return MergeRepairStep::Wait;
    }
    let Some(carried) = driver.carried_revision else {
        if !chat.host_running {
            return MergeRepairStep::StartHost;
        }
        return if MergeRepairDriver::due(driver.next_offer, now) {
            MergeRepairStep::Carry(instruction.clone())
        } else {
            MergeRepairStep::Wait
        };
    };
    if chat.revision < carried || !chat.at_rest {
        return MergeRepairStep::Wait;
    }
    if chat.offers_hand_back {
        let handed = driver
            .handed_back
            .as_ref()
            .is_some_and(|(head, retry)| *head == chat.head_oid && now < *retry);
        return if handed {
            MergeRepairStep::Wait
        } else {
            MergeRepairStep::HandBack {
                head_oid: chat.head_oid.clone(),
            }
        };
    }
    if MergeRepairDriver::due(driver.ended_reported, now) {
        MergeRepairStep::ReportEnded {
            instruction_id: instruction.instruction_id.clone(),
        }
    } else {
        MergeRepairStep::Wait
    }
}

/// Returns newly opened asset-repo worktrees to register with the manager (whose gate builds all
/// repos); each set is sent once, with refused sets retried after a hold.
pub(crate) fn repair_worktrees_to_register(
    phase: &MergeRepairPhase,
    chat: &RepairChatView,
    driver: &MergeRepairDriver,
    now: Instant,
) -> Option<Vec<RepositoryWorktree>> {
    let binding = phase.repair_chat.as_ref()?;
    let unregistered = chat.app_worktrees.iter().any(|worktree| {
        !binding
            .repositories
            .iter()
            .any(|known| known.name == worktree.name)
    });
    (unregistered
        && driver.registered.as_ref() != Some(&chat.app_worktrees)
        && MergeRepairDriver::due(driver.registration_retry, now))
    .then(|| chat.app_worktrees.clone())
}

/// True when the chat's repairs are done (result accepted or given up); unchanged-commit retries
/// stay open until their gate passes or integration moves on.
pub(crate) fn repair_chat_finished(snapshot: &ManagerSnapshot, chat_id: &str) -> bool {
    let carried = snapshot
        .repairs
        .iter()
        .filter(|repair| {
            repair
                .repair_chat
                .as_ref()
                .is_some_and(|binding| binding.chat_id == chat_id)
        })
        .collect::<Vec<_>>();
    let Some(last) = carried.iter().max_by_key(|repair| repair.created_unix_ms) else {
        return false;
    };
    let settled = carried.iter().all(|repair| {
        matches!(
            repair.status,
            RepairStatus::Approved | RepairStatus::Rejected | RepairStatus::Superseded
        )
    });
    if !settled {
        return false;
    }
    // Done once recorded, though both reapers keep the workspace (`RepairRecord::awaits_its_gate`)
    // until its gate passes so a failed gate can route the follow-up repair back to this unarchived
    // chat.
    if matches!(last.status, RepairStatus::Approved | RepairStatus::Rejected) {
        return true;
    }
    // Nothing was taken from a chat that asked for its unchanged commit to be
    // tried again, so it stays until that gate has passed or the integration
    // has moved on.
    let left = last.resulting_oid.as_deref().unwrap_or(&last.before_oid);
    let moved_on = snapshot.integration.validated_oid.is_some()
        || snapshot.integration.oid.as_deref() != Some(left);
    let busy = matches!(
        snapshot.phase,
        ManagerPhase::Validating { .. }
            | ManagerPhase::WaitingForValidationPrerequisite { .. }
            | ManagerPhase::RepairingInChat { .. }
            | ManagerPhase::WaitingForRepairCapacity { .. }
            | ManagerPhase::AwaitingRepairApproval { .. }
            | ManagerPhase::AwaitingUnexpectedRepairDecision { .. }
    );
    moved_on && !busy
}

impl Mutator {
    /// A terminal host refusal is reported to the daemon, never silently retried.
    pub(super) fn report_disabled_merge_repair(
        &mut self,
        result: &FrontendHostOperationResult,
    ) -> bool {
        let ChatHostWireCommand::CarryMergeRepair { repair } = &result.command else {
            return false;
        };
        if !result
            .response
            .as_ref()
            .is_ok_and(ChatHostWireResponse::merge_repair_provider_disabled)
        {
            return false;
        }
        let identity = result.identity.clone();
        let command = result.command.clone();
        let request_id = result.request_id.clone();
        let response = result.response.as_ref().unwrap().clone();
        let instruction_id = repair.instruction_id.clone();
        let operation_id = repair.operation_id.clone();
        let chat_id = self
            .chats
            .by_identity(&identity)
            .map(|entry| entry.shared.branch.clone())
            .unwrap_or_default();
        self.merge_repair_driver.provider_refused_instruction = Some(instruction_id.clone());
        let queued = self
            .merge_manager
            .socket_path
            .clone()
            .is_some_and(|socket| {
                let identity = identity.clone();
                let command = command.clone();
                let response = response.clone();
                let request_id = request_id.clone();
                matches!(
                    self.filesystem(
                        format!("repair-provider-refused:{instruction_id}"),
                        crate::frontend::filesystem::ProgressLabel::silent(),
                        move || {
                            crate::report_merge_repair_provider_refused(
                                &socket,
                                &operation_id,
                                &chat_id,
                                &instruction_id,
                            )
                        },
                        move |window, reported| {
                            // Only fences this exchange; clearing here lets a concurrently
                            // re-enabled provider keep the instruction ready while the next phase
                            // owns stopping.
                            if window.merge_repair_driver.instruction_id.as_deref()
                                == Some(request_id.as_str())
                            {
                                window.merge_repair_driver.provider_refused_instruction = None;
                            }
                            if reported.is_err() {
                                // A running older daemon may not know the new action. Keep
                                // the existing bounded retry with the original instruction.
                                window.retry_disabled_merge_repair(
                                    &identity,
                                    &command,
                                    &request_id,
                                    response,
                                );
                            }
                        }
                    ),
                    Ok(true)
                )
            });
        if !queued {
            self.retry_disabled_merge_repair(&identity, &command, &request_id, response);
        }
        true
    }

    fn retry_disabled_merge_repair(
        &mut self,
        identity: &str,
        command: &ChatHostWireCommand,
        request_id: &str,
        mut response: ChatHostWireResponse,
    ) {
        self.merge_repair_driver.provider_refused_instruction = None;
        let Some(entry) = self.chats.by_identity_mut(identity) else {
            return;
        };
        let pending = &mut entry.shared.pending_host_operations;
        if reserve_frontend_host_operation_with_id(pending, command, Some(request_id)).is_err() {
            return;
        }
        response.retryable = true;
        let reply = Ok(response);
        settle_frontend_host_operation(pending, command, request_id, &reply);
        schedule_frontend_held_retry(
            pending,
            command,
            request_id,
            &reply,
            seeddesk_core::clock::behaviour(),
        );
        self.frames.invalidate();
    }

    pub(super) fn merge_repair_operation_of(&self, index: usize) -> Option<String> {
        let identity = self.chats[index].identity();
        let snapshot = self.merge_manager_model.snapshot.as_deref()?;
        let bound = |binding: &RepairChatBinding| {
            chat_identity_in_proposal(&binding.chat_id) == Some(identity)
        };
        if let ManagerPhase::RepairingInChat {
            operation_id,
            repair_chat: Some(binding),
            ..
        } = &snapshot.phase
        {
            if bound(binding) {
                return Some(operation_id.clone());
            }
        }
        snapshot
            .repairs
            .iter()
            .filter(|repair| repair.repair_chat.as_ref().is_some_and(bound))
            .max_by_key(|repair| repair.created_unix_ms)
            .map(|repair| repair.operation_id.clone())
    }

    fn repair_chat_view(&self, index: usize) -> RepairChatView {
        let entry = &self.chats[index];
        let shared = &entry.shared;
        RepairChatView {
            host_running: shared.host.is_some(),
            revision: shared.host_revision,
            at_rest: chat_is_at_rest(entry),
            offers_hand_back: entry.candidate_action() == Some(CandidateAction::UseAsMergeRepair),
            head_oid: shared.workspace_head_oid.clone(),
            app_worktrees: shared
                .app_worktrees
                .iter()
                .map(|worktree| RepositoryWorktree {
                    name: worktree.repository.clone(),
                    worktree: worktree.path.clone(),
                })
                .collect(),
        }
    }

    fn register_merge_repair_worktrees(
        &mut self,
        index: usize,
        phase: &MergeRepairPhase,
        view: &RepairChatView,
        now: Instant,
    ) {
        let (Some(worktrees), Some(binding), Some(socket_path)) = (
            repair_worktrees_to_register(phase, view, &self.merge_repair_driver, now),
            phase.repair_chat.clone(),
            self.merge_manager.socket_path.clone(),
        ) else {
            return;
        };
        let identity = self.chats[index].identity().to_owned();
        let operation_id = phase.operation_id.clone();
        let base_oid = phase.base_oid.clone();
        let registered = worktrees.clone();
        let queued = self.filesystem(
            format!("repair-worktrees:{operation_id}"),
            crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Registering the repair chat's worktrees…",
            ),
            move || {
                register_merge_repair_chat(
                    &socket_path,
                    &operation_id,
                    &binding.chat_id,
                    &binding.worktree,
                    &base_oid,
                    registered,
                )
            },
            move |window, result| {
                let Err(error) = result else {
                    return;
                };
                let detail = format!("{error:#}");
                let _ = diagnostic_line(format!(
                    "mutator_merge_repair_worktrees_unregistered chat={identity} error={}\n",
                    serde_json::to_string(&detail).unwrap_or_default()
                ));
                // The refusal says what to put right; once the chat may have,
                // the same worktrees are registered again.
                window
                    .merge_repair_driver
                    .registration_refused(seeddesk_core::clock::behaviour());
                if let Some(index) = window.chats.index_of(&identity) {
                    window.report_chat_failure(
                        index,
                        format!(
                            "The Merge Manager could not add this chat's new worktrees to its \
                             repair yet: {detail}"
                        ),
                    );
                }
            },
        );
        // A registration that could not be queued is asked again on the next
        // turn; one that was is asked once.
        if matches!(queued, Ok(true)) {
            self.merge_repair_driver.registered(worktrees);
        }
    }

    pub(super) fn drive_merge_repair(&mut self) {
        // Only the window that runs the manager carries its repairs; an
        // auxiliary window would only race it.
        if self.merge_manager.socket_path.is_none() {
            return;
        }
        let Some(snapshot) = self.merge_manager_model.snapshot.clone() else {
            return;
        };
        self.archive_finished_repair_chats(&snapshot);
        let phase = merge_repair_phase(&snapshot);
        self.publish_merge_repair_chat(phase.as_ref().and_then(|phase| phase.repair_chat.as_ref()));
        let Some(phase) = phase else {
            self.merge_repair_driver.provider_refused_instruction = None;
            self.merge_repair_driver.next_offer = None;
            return;
        };
        self.merge_repair_driver.follow(
            &phase.operation_id,
            phase
                .instruction
                .as_ref()
                .map(|instruction| instruction.instruction_id.as_str()),
        );
        let index = phase
            .repair_chat
            .as_ref()
            .and_then(|binding| chat_identity_in_proposal(&binding.chat_id))
            .and_then(|identity| self.chats.index_of(identity));
        let now = seeddesk_core::clock::behaviour();
        if let Some(index) = index {
            if self.chats[index].chat.archived
                && !self
                    .workers
                    .filesystem
                    .pending(&format!("archive:{}", self.chats[index].identity()))
            {
                // Restores an archived chat still needed by an active repair without counting as a
                // user restore, so it will re-archive once this repair finishes.
                let identity = self.chats[index].identity().to_owned();
                let _ = diagnostic_line(format!(
                    "mutator_merge_repair_chat_restored chat={identity}\n"
                ));
                self.merge_repair_driver.archived.remove(&identity);
                self.set_chat_archived(index, false);
                return;
            }
        }
        let view = index.map(|index| self.repair_chat_view(index));
        if let (Some(index), Some(view)) = (index, view.as_ref()) {
            self.register_merge_repair_worktrees(index, &phase, view, now);
        }
        // Only a bound chat this window does not list could have gone, and
        // only a creation that is due could replace it, so the filesystem is
        // asked nothing on the ordinary poll.
        let bound_worktree_exists = match (&phase.repair_chat, index) {
            (Some(binding), None) if self.merge_repair_driver.creation_due(now) => {
                let exists = binding.worktree.is_dir();
                if exists {
                    // Not listed here yet, but there: look again only once
                    // the same hold a creation waits out has passed.
                    self.merge_repair_driver.began_creating(now);
                }
                exists
            }
            _ => true,
        };
        match next_merge_repair_step(
            &phase,
            view.as_ref(),
            bound_worktree_exists,
            &self.merge_repair_driver,
            now,
        ) {
            MergeRepairStep::Wait => {}
            MergeRepairStep::CreateChat => {
                self.merge_repair_driver.began_creating(now);
                let declined = phase.operation
                    == seeddesk_workflow::merge_manager_protocol::GitOperationKind::DeclinedDependencyLanding;
                let draft = declined.then(|| {
                    snapshot
                        .dependency_approval
                        .as_ref()
                        .map(manager_dependency_draft_text)
                        .unwrap_or_else(|| {
                            crate::ui::view::panels_localization::format(
                                "manager.dependency.draft_intro",
                                &[("oid", crate::short_oid(&phase.base_oid)), ("releases", "")],
                            )
                        })
                });
                if let Err(error) = self.create_merge_repair_chat(
                    &phase.operation_id,
                    &phase.base_oid,
                    &phase.repositories,
                    declined,
                    draft,
                ) {
                    let _ = diagnostic_line(format!(
                        "mutator_merge_repair_chat_unavailable operation={} error={}\n",
                        phase.operation_id,
                        serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                    ));
                }
            }
            MergeRepairStep::StartHost => {
                let Some(index) = index else { return };
                if self.chats[index].shared.host_start_pending {
                    return;
                }
                self.merge_repair_driver.offered(now);
                if let Err(error) =
                    self.start_chat_host(index, FrontendHostStartPurpose::DelegatedRepair)
                {
                    self.report_chat_failure(
                        index,
                        format!(
                            "The Merge Manager's repair could not be handed to this chat yet: {error:#}"
                        ),
                    );
                }
            }
            MergeRepairStep::Carry(repair) => {
                let Some(index) = index else { return };
                self.merge_repair_driver.offered(now);
                let request_id = repair.instruction_id.clone();
                if let Err(error) = self.request_private_chat_host_with_id(
                    index,
                    ChatHostWireCommand::CarryMergeRepair { repair },
                    &request_id,
                ) {
                    let _ = diagnostic_line(format!(
                        "mutator_merge_repair_instruction_unsent chat={} error={}\n",
                        self.chats[index].identity(),
                        serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                    ));
                }
            }
            MergeRepairStep::HandBack { head_oid } => {
                let Some(index) = index else { return };
                self.merge_repair_driver.handed_back(&head_oid, now);
                let _ = diagnostic_line(format!(
                    "mutator_merge_repair_hand_back chat={} operation={} head={head_oid}\n",
                    self.chats[index].identity(),
                    phase.operation_id
                ));
                self.queue_hosted_candidate(
                    index,
                    CandidateAction::UseAsMergeRepair,
                    CandidateRequest::Ordinary,
                );
            }
            MergeRepairStep::ReportEnded { instruction_id } => {
                let (Some(binding), Some(socket_path)) = (
                    phase.repair_chat.clone(),
                    self.merge_manager.socket_path.clone(),
                ) else {
                    return;
                };
                self.merge_repair_driver.reported_end(now);
                let operation_id = phase.operation_id.clone();
                let _ = diagnostic_line(format!(
                    "mutator_merge_repair_attempt_ended operation={operation_id} instruction={instruction_id}\n"
                ));
                let spawned = thread::Builder::new()
                    .name("mutator-merge-repair-ended".to_owned())
                    .spawn(move || {
                        if let Err(error) = end_merge_repair_attempt(
                            &socket_path,
                            &operation_id,
                            &binding.chat_id,
                            &instruction_id,
                        ) {
                            let _ = diagnostic_line(format!(
                                "mutator_merge_repair_attempt_end_unsent operation={operation_id} error={}\n",
                                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                            ));
                        }
                    });
                if spawned.is_err() {
                    self.merge_repair_driver.ended_reported = None;
                }
            }
        }
    }

    /// Publishes the active repair chat to the Test Worker Pool so its gates share the manager's
    /// priority class (skipping deleting chats); writes diffs on the disk worker and retries if
    /// busy.
    pub(super) fn publish_merge_repair_chat(&mut self, binding: Option<&RepairChatBinding>) {
        if self.workers.filesystem.close_requested {
            return;
        }
        let carrying = binding.and_then(|binding| chat_identity_in_proposal(&binding.chat_id));
        let desired = || {
            self.chats
                .maintained()
                .zip(working_list_places(self.chats.maintained().map(|entry| {
                    (entry.identity(), entry.chat.archived || entry.chat.deleting)
                })))
                .map(|(entry, (_, place))| {
                    (
                        entry.identity(),
                        metadata_publication::PublicationValue::Repair(
                            Some(entry.identity()) == carrying && !entry.chat.deleting,
                            place,
                            entry.chat.high_priority,
                            entry.chat.side_queue,
                            entry.chat.deleting,
                        ),
                    )
                })
        };
        if self.scheduler_publications.unchanged(
            metadata_publication::PublicationKind::Repair,
            desired(),
            seeddesk_core::clock::behaviour(),
        ) {
            return;
        }
        let desired = desired()
            .map(|(identity, value)| (identity.to_owned(), value))
            .collect();
        let changed = self.scheduler_publications.due(
            metadata_publication::PublicationKind::Repair,
            desired,
            seeddesk_core::clock::behaviour(),
        );
        if changed.is_empty() {
            return;
        }
        let attempted = changed.clone();
        let store = self.chat_store.clone();
        let queued = self.filesystem_once(
            "chat-merge-repair-classes".to_owned(),
            crate::frontend::filesystem::ProgressLabel::silent(),
            move || {
                changed
                    .into_iter()
                    .map(|(identity, value)| {
                        let metadata_publication::PublicationValue::Repair(carries, ..) = &value
                        else {
                            unreachable!()
                        };
                        let result = store.write_chat_carries_merge_repair(&identity, *carries);
                        (identity, value, result)
                    })
                    .collect::<Vec<_>>()
            },
            |window, results| {
                window.finish_metadata_publication(
                    metadata_publication::PublicationKind::Repair,
                    results,
                    false,
                )
            },
        );
        if let Err(error) = queued {
            let detail = format!("{error:#}");
            self.finish_metadata_publication(
                metadata_publication::PublicationKind::Repair,
                attempted
                    .into_iter()
                    .map(|(identity, value)| {
                        (identity, value, Err(anyhow::anyhow!(detail.clone())))
                    })
                    .collect(),
                true,
            );
        }
    }

    /// Archives finished repair chats unless the user ever posted in them, one is currently open,
    /// its agent is still running, or it holds an active trusted card.
    fn archive_finished_repair_chats(&mut self, snapshot: &ManagerSnapshot) {
        let finished = self
            .chats
            .maintenance_entries()
            .filter(|(index, entry)| {
                entry.chat.repair.is_some()
                    && !entry.chat.archived
                    && !entry.chat.person_has_written()
                    && entry.chat.input.text().is_empty()
                    && !self.merge_repair_driver.archived.contains(entry.identity())
                    && self.active_chat != Some(*index)
                    && !entry.agent_is_running()
                    && !entry.awaits_trusted_decision()
                    && !self
                        .workers
                        .filesystem
                        .pending(&format!("archive:{}", entry.identity()))
            })
            .filter(|(_, entry)| {
                snapshot.repairs.iter().any(|repair| {
                    repair.repair_chat.as_ref().is_some_and(|binding| {
                        chat_identity_in_proposal(&binding.chat_id) == Some(entry.identity())
                            && repair_chat_finished(snapshot, &binding.chat_id)
                    })
                })
            })
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        for index in finished {
            self.merge_repair_driver
                .archived
                .insert(self.chats[index].identity().to_owned());
            let _ = diagnostic_line(format!(
                "mutator_merge_repair_chat_archived chat={}\n",
                self.chats[index].identity()
            ));
            self.set_chat_archived(index, true);
        }
    }
}
