use super::super::{
    ChatHostRuntime, HandoverPreparation, MERGE_AGENT_STILL_WORKING,
    MERGE_REPAIR_INSTRUCTION_ITEM_PREFIX, PROPOSAL_CONFLICT_INSTRUCTION_ITEM_PREFIX,
};
use crate::host::wake::WakeCause;
use crate::{
    accept_merge_repair_chat, activate_prepared_preview, agent_is_working,
    complete_candidate_approval, diagnostic_line, ensure_mixed_history_attachment,
    freeze_documentation_candidate, freeze_unreviewed_candidate, merge_instruction,
    merge_into_worktree, merge_into_worktree_on_branch, merge_notice,
    merge_proposal_conflict_into_worktree, merge_repair_handover_request_id,
    merge_repair_instruction_text, mixed_handover_prompt, prepare_preview_candidate,
    proposal_conflict_clean_merge_instruction, proposal_conflict_handover_request_id,
    proposal_conflict_renewal_instruction, release_merge_approval, release_preview_activation,
    report_preview_step, resolve_chat_merge_source, roll_back_stopped_merge, short_oid, AgentModel,
    CandidateAction, CandidateApprovalAuthorization, CandidateApprovalFailure,
    CandidateApprovalRequest, CandidateRequest, ChatAgent, ChatHostWireCommand,
    ChatHostWireRequest, HostCommand, HostCommandItemScope, HostCommandReply, HostCommandRequest,
    HotReloadEligibility, IncomingMerge, MergeRepairInstruction, MergeSource, MergeWorktreeState,
    PreviewStep, ProposalConflictMerge, StableCommandSpeaker, StableUserOperation,
    TranscriptRecord, HOST_COMMAND_ITEM_NAMESPACE, PROPOSAL_CONFLICT_RETURN,
};
use anyhow::{bail, ensure, Context, Result};
use std::path::Path;
use std::time::Instant;

impl ChatHostRuntime {
    /// Clears the deferral on a merge-only host once its merge finishes so it becomes terminal and
    /// goes back to sleep (running no provider and holding no build offer).
    pub(in crate::host::runtime) fn release_merge_only_host(&mut self) {
        if !self.merge_only_host || self.host.session.runner.is_some() {
            return;
        }
        self.host.session.retains_dormant_build = false;
        self.merge_only_host = false;
    }

    /// Unparks an agent before a Merge Manager handoff so it does not loop refusing handoffs.
    /// Single-agent starts its provider for the resume before the instruction; mixed leaves the
    /// resume queued without starting a provider so the handover delivers both.
    fn end_wait_for_merge_manager_handoff(&mut self) -> Result<()> {
        if !self.provider_parked() {
            return Ok(());
        }
        if self.core.agent.is_mixed() {
            self.end_suspension_for_input(WakeCause::MergeManager)?;
            self.provider_recovery_retry.reset();
            Ok(())
        } else {
            self.wake_suspension_for_input(WakeCause::MergeManager)
        }
    }

    /// No-op for mixed chats (their instruction waits in transcript until next handover); for
    /// single-agent chats with no running provider, starts or resumes the existing backend
    /// conversation because the conflict now requires an agent.
    fn ensure_agent_for_stopped_merge(&mut self) -> Result<()> {
        if self.core.agent.is_mixed() {
            return Ok(());
        }
        self.start_deferred_provider()
    }

    /// Runs Git merge before involving an agent so clean/no-op merges start no provider, and
    /// prepared chats never start their opening turn even on conflict. If starting the agent fails
    /// after a newly opened conflict, rolls back only the stopped merge
    /// (`roll_back_stopped_merge`).
    pub(in crate::host::runtime) fn execute_merge(
        &mut self,
        request: &ChatHostWireRequest,
        source: MergeSource,
    ) -> Result<String> {
        self.execute_merge_with_admission_boundary(request, source, |_, _, _| {})
    }

    fn execute_merge_with_admission_boundary(
        &mut self,
        request: &ChatHostWireRequest,
        source: MergeSource,
        after_admission: impl FnOnce(&mut Self, &mut ChatHostWireRequest, &HostCommandRequest),
    ) -> Result<String> {
        if let Some(reason) = crate::coordination::quarantine_refusal(
            &self.host.session.ownership.store,
            &self.host.session.workspace.identity,
        ) {
            bail!(reason);
        }
        let mut request = request.clone();
        ensure!(
            !agent_is_working(
                &self.core.status,
                self.core.background_tasks,
                self.core.live_subordinate_agents,
            ),
            "{MERGE_AGENT_STILL_WORKING}"
        );
        let workspace = self.host.session.workspace.clone();
        ensure!(
            workspace.has_worktree() || !workspace.app_worktrees.is_empty(),
            "{}",
            crate::NO_WORKTREE_TO_MERGE_INTO
        );
        // Maps each opened worktree to its corresponding source (SeedDesk's `source`; asset repos'
        // clone branch for canonical or Merge Manager integration for integration). All sources
        // resolve before any merge starts so unreadable sources make no partial changes.
        let mut planned = Vec::new();
        if workspace.has_worktree() {
            let incoming = resolve_chat_merge_source(
                source,
                &workspace.canonical_root,
                &workspace.base_branch,
            )?;
            planned.push(PlannedMerge {
                repository: None,
                worktree: workspace.path.clone(),
                described: source.describe(&workspace.base_branch),
                incoming,
            });
        }
        let integration_reference = seeddesk_asset_repositories::landing::integration_reference(
            &seeddesk_asset_repositories::landing::manager_key(&workspace.common_git_directory),
        );
        for app in &workspace.app_worktrees {
            let repository = app.repository()?;
            let integration = match source {
                MergeSource::Integration => {
                    crate::existing_commit_in(&repository, &integration_reference)?
                }
                MergeSource::Canonical => None,
            };
            let (incoming, described) = match integration {
                Some(incoming) => (
                    incoming,
                    format!("the Merge Manager's integration of {}", app.repository),
                ),
                // A repository the manager integrates nothing in has its
                // clone's branch as its whole project; one whose branch still
                // has no commit has nothing to bring in.
                None => {
                    let branch = format!("refs/heads/{}", app.base_branch);
                    let Some(incoming) = crate::existing_commit_in(&repository, &branch)? else {
                        continue;
                    };
                    (
                        incoming,
                        format!("{}'s {}", app.repository, app.base_branch),
                    )
                }
            };
            planned.push(PlannedMerge {
                repository: Some(app.repository.clone()),
                worktree: app.path.clone(),
                described,
                incoming,
            });
        }
        // Resolve every pre-merge state before modifying any target.
        let planned = planned
            .into_iter()
            .map(|plan| {
                let before = MergeWorktreeState::read_for_branch(
                    &workspace.git_places_for(&plan.worktree)?.open()?,
                    &workspace.branch,
                )?;
                Ok((plan, before))
            })
            .collect::<Result<Vec<_>>>()?;
        let mut admitted = if self.core.has_agent_input() {
            let intent = HostCommandRequest {
                personal_takeover: None,
                request_id: request.request_id.clone(),
                deadline_unix_ms: request.deadline_unix_ms,
                durable_item: None,
                command: HostCommand::Instruction {
                    text: format!(
                        "SeedDesk immutable merge intent v1\n{}",
                        serde_json::to_string(
                            &planned
                                .iter()
                                .map(|(plan, _)| (&plan.worktree, &plan.described, &plan.incoming))
                                .collect::<Vec<_>>()
                        )?
                    ),
                },
            };
            match self.host.reserve(intent.clone()) {
                super::super::HostCommandReservation::Admitted(admitted) => {
                    after_admission(self, &mut request, &intent);
                    Some(admitted)
                }
                super::super::HostCommandReservation::Settled(HostCommandReply::Replayed(
                    outcome,
                )) => {
                    ensure!(outcome.accepted(), "the merge instruction was not accepted");
                    return Ok(crate::host_command_outcome_label(&outcome));
                }
                super::super::HostCommandReservation::Settled(
                    HostCommandReply::Rejected(reason) | HostCommandReply::Retry(reason),
                ) => bail!("{reason}"),
                super::super::HostCommandReservation::Settled(HostCommandReply::Applied(_)) => {
                    bail!("merge admission unexpectedly applied an instruction")
                }
            }
        } else {
            None
        };
        let mut stopped = Vec::new();
        let mut finished = Vec::new();
        for (plan, before) in planned {
            let merge = workspace
                .git_places_for(&plan.worktree)
                .and_then(|places| {
                    merge_into_worktree_on_branch(
                        &places,
                        &plan.incoming,
                        &plan.described,
                        &mut |text| {
                            self.core.apply_and_record(TranscriptRecord::System {
                                text,
                                at_unix_ms: None,
                            });
                        },
                    )
                })
                .unwrap_or_else(|error| IncomingMerge::Refused {
                    incoming: plan.incoming.clone(),
                    reason: format!("{error:#}"),
                });
            let _ = diagnostic_line(format!(
                "mutator_hosted_merge chat={} source={} repository={} outcome={} incoming={}\n",
                workspace.identity,
                source.diagnostic_name(),
                plan.repository
                    .as_deref()
                    .unwrap_or(crate::SEEDDESK_REPOSITORY_NAME),
                merge.diagnostic_name(),
                short_oid(merge.incoming())
            ));
            if matches!(merge, IncomingMerge::Merged { .. }) {
                self.core.apply_and_record(TranscriptRecord::System {
                    text: match &plan.repository {
                        None => format!(
                            "Merged {} at {} into this chat's branch.",
                            plan.described,
                            short_oid(merge.incoming())
                        ),
                        Some(repository) => format!(
                            "Merged {} at {} into this chat's {repository} worktree.",
                            plan.described,
                            short_oid(merge.incoming())
                        ),
                    },
                    at_unix_ms: None,
                });
            }
            match merge_instruction(&merge, &plan.described) {
                Some(instruction) => stopped.push((plan, merge, before, instruction)),
                None => finished.push(
                    merge_notice(&merge, &plan.described)
                        .unwrap_or_else(|| format!("Merged {}.", plan.described)),
                ),
            }
        }
        if stopped.is_empty() {
            self.host.session.refresh_workspace();
            self.revision = self.revision.wrapping_add(1).max(1);
            return Ok(finished.join(" "));
        }
        if !self.core.has_agent_input() {
            // Even a genuine conflict is not consent to start a prepared chat.
            // Undo only a conflict this request opened; a lock refusal or an
            // existing operation must leave the worktree exactly as found.
            let mut states = Vec::new();
            let mut details = Vec::new();
            for (plan, merge, before, _) in &stopped {
                states.push(
                    match workspace
                        .git_places_for(&plan.worktree)
                        .and_then(|places| roll_back_stopped_merge(&places, merge, before))
                    {
                        Ok(true) => {
                            "This merge was undone; the previous work is preserved.".to_owned()
                        }
                        Ok(false) => "The worktree was left as Git left it.".to_owned(),
                        Err(error) => format!("The stopped merge could not be undone: {error:#}"),
                    },
                );
                details.push(match merge {
                    IncomingMerge::Refused { reason, .. } => format!("Git reported: {reason}"),
                    _ => "Git found conflicting changes.".to_owned(),
                });
            }
            self.host.session.refresh_workspace();
            self.revision = self.revision.wrapping_add(1).max(1);
            let described = stopped
                .iter()
                .map(|(plan, ..)| plan.described.clone())
                .collect::<Vec<_>>()
                .join(" and ");
            bail!(
                "Could not merge {described}. This chat has not started, and its prepared \
                 opening has not been sent. {} {} Retry the merge after resolving the problem, \
                 or send the opening when you want the agent to work on it.",
                states.join(" "),
                details.join(" ")
            );
        }
        if let Err(error) = self.ensure_agent_for_stopped_merge() {
            let mut rolled_back_all = true;
            let mut unreadable = false;
            for (plan, merge, before, _) in &stopped {
                let rolled_back = workspace
                    .git_places_for(&plan.worktree)
                    .and_then(|places| roll_back_stopped_merge(&places, merge, before));
                let _ = diagnostic_line(format!(
                    "mutator_hosted_merge_agent_start_failed chat={} outcome={} rolled_back={} reason={}\n",
                    workspace.identity,
                    merge.diagnostic_name(),
                    match &rolled_back {
                        Ok(true) => "yes",
                        Ok(false) => "no",
                        Err(_) => "failed",
                    },
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
                match rolled_back {
                    Ok(true) => {}
                    Ok(false) => rolled_back_all = false,
                    Err(_) => unreadable = true,
                }
            }
            self.host.session.refresh_workspace();
            self.revision = self.revision.wrapping_add(1).max(1);
            return Err(error).context(if unreadable {
                "Git stopped in this merge, no agent could be started to finish it, and the \
                 worktree could not be read to undo it; inspect it before writing to this chat"
            } else if rolled_back_all {
                "Git stopped in this merge and no agent could be started to finish it, so \
                 the merge was undone and the branch is exactly as it was"
            } else {
                "Git stopped in this merge and no agent could be started to finish it; the \
                 worktree was left as Git left it because this operation is not what put it \
                 there"
            });
        }
        let instruction = stopped
            .iter()
            .map(|(plan, _, _, instruction)| match &plan.repository {
                None => instruction.clone(),
                Some(repository) => format!(
                    "In this chat's {repository} worktree, `{}`:\n\n{instruction}",
                    plan.worktree.display()
                ),
            })
            .collect::<Vec<_>>()
            .join("\n\n");
        let mut ticket = admitted
            .take()
            .context("a started merge has no admission ticket")?;
        ticket.bind_instruction_text(instruction)?;
        let reply = self.host.apply_admitted(&mut self.core, ticket);
        ensure!(
            matches!(
                reply,
                HostCommandReply::Applied(ref outcome) | HostCommandReply::Replayed(ref outcome)
                    if outcome.accepted()
            ),
            "the merge stopped but its durable agent instruction was refused"
        );
        self.host.session.refresh_workspace();
        self.revision = self.revision.wrapping_add(1).max(1);
        Ok("the merge needs the agent; its instruction was recorded durably".to_owned())
    }

    pub(super) fn mixed_handover_command(&self, model: AgentModel) -> Result<HostCommand> {
        let identity = &self.host.session.workspace.identity;
        let fed = self
            .host
            .session
            .roster
            .as_ref()
            .context("the mixed chat has no durable model roster")?
            .fed(model);
        let handed = self.core.transcript_messages_total;
        let history_gaps = self.core.mixed_handover_history_gaps(fed, handed);
        let mut text = mixed_handover_prompt(
            &self.core.messages,
            fed.saturating_sub(self.core.transcript_base),
            model,
            self.core.duplicated_message_boundary(),
        );
        if history_gaps > 0 {
            let history =
                ensure_mixed_history_attachment(&self.host.session.ownership.store, identity)?;
            text.push_str(&format!(
                "\n\nThe complete append-only chat history, including {} message(s) in this \
                 handoff whose text is absent or retained only as a suffix in the bounded recent \
                 excerpt, is mounted read-only at {}. Read that file before answering whenever \
                 the older context can affect the work.",
                history_gaps,
                history.display()
            ));
        }
        Ok(HostCommand::Handover {
            text,
            model,
            fed: handed,
        })
    }

    /// Takes back a proposal conflict using the manager operation UUID as the wire request UUID;
    /// durable instruction and mixed-chat handover IDs derive from it so restarts resume
    /// idempotently without duplicating instructions or turns.
    pub(in crate::host::runtime) fn execute_proposal_conflict_merge(
        &mut self,
        request: &ChatHostWireRequest,
        conflict: &ProposalConflictMerge,
    ) -> Result<String> {
        if let Some(reason) = crate::coordination::quarantine_refusal(
            &self.host.session.ownership.store,
            &self.host.session.workspace.identity,
        ) {
            bail!(reason);
        }
        ensure!(
            request.request_id == conflict.operation_id,
            "the proposal conflict must use its manager operation as its request identity"
        );
        // A proposal of a chat without a SeedDesk worktree changes app
        // repositories alone: nothing of SeedDesk's is merged there.
        let merges_seeddesk = self.host.session.workspace.has_worktree();
        ensure!(
            merges_seeddesk || !conflict.repositories.is_empty(),
            "{}",
            crate::NO_WORKTREE_TO_MERGE_INTO
        );
        ensure!(
            !agent_is_working(
                &self.core.status,
                self.core.background_tasks,
                self.core.live_subordinate_agents,
            ),
            "{MERGE_AGENT_STILL_WORKING}"
        );
        if let ChatAgent::Single { model } = self.core.agent {
            ensure!(
                model == conflict.model,
                "the proposal was authored by {}, but this chat runs {}",
                conflict.model.full_label(),
                model.full_label()
            );
        }
        let mut targets = Vec::new();
        if merges_seeddesk {
            targets.push((
                self.host.session.workspace.path.clone(),
                "the Merge Manager's delegated integration".to_owned(),
                conflict.clone(),
            ));
        }
        for repository in &conflict.repositories {
            let worktree = self
                .host
                .session
                .workspace
                .app_worktree(&repository.name)
                .with_context(|| {
                    format!(
                        "this chat has no worktree in {}, where its proposal conflicted",
                        repository.name
                    )
                })?
                .path
                .clone();
            targets.push((
                worktree.clone(),
                format!(
                    "the Merge Manager's integration of the asset repository {} (this chat's worktree {})",
                    repository.name,
                    worktree.display()
                ),
                ProposalConflictMerge {
                    proposal_oid: repository.proposal_oid.clone(),
                    integration_oid: repository.integration_oid.clone(),
                    repositories: Vec::new(),
                    ..conflict.clone()
                },
            ));
        }
        let mut merges = Vec::new();
        for (worktree, described, target) in targets {
            let places = self.host.session.workspace.git_places_for(&worktree)?;
            let before = MergeWorktreeState::read(&places.open()?)?;
            let merge =
                merge_proposal_conflict_into_worktree(&places, &target, &described, &mut |text| {
                    self.core.apply_and_record(TranscriptRecord::System {
                        text,
                        at_unix_ms: None,
                    });
                })?;
            let _ = diagnostic_line(format!(
                "mutator_proposal_conflict_merge chat={} proposal={} operation={} outcome={} incoming={} model={}\n",
                self.host.session.workspace.identity,
                conflict.proposal_id,
                conflict.operation_id,
                merge.diagnostic_name(),
                short_oid(merge.incoming()),
                conflict.model.context_key(),
            ));
            if matches!(merge, IncomingMerge::Merged { .. }) {
                self.host.session.refresh_workspace();
                self.core.apply_and_record(TranscriptRecord::System {
                    text: format!(
                        "Merged {described} at {} into this chat's branch.",
                        short_oid(merge.incoming())
                    ),
                    at_unix_ms: None,
                });
            }
            merges.push((worktree, described, merge, before));
        }
        // Always pass the manager's reason even if Git did not stop: a chat already holding the
        // integration would otherwise receive an empty no-op merge, making a returned conflict look
        // finished.
        let stopped = merges
            .iter()
            .filter_map(|(_, described, merge, _)| merge_instruction(merge, described))
            .collect::<Vec<_>>();
        let stopped = (!stopped.is_empty()).then(|| stopped.join("\n\n"));
        // Unlike ordinary merges, a clean proposal-conflict merge still requires the agent because
        // the proposal cannot re-enter the merge queue until this chat's gate checks the resulting
        // commit.
        let merged_cleanly = merges
            .iter()
            .filter(|(_, _, merge, _)| {
                matches!(
                    merge,
                    IncomingMerge::Merged { .. } | IncomingMerge::AlreadyCurrent { .. }
                )
            })
            .map(|(_, described, _, _)| described.as_str())
            .collect::<Vec<_>>();
        let instruction = match (stopped, conflict.notice.as_deref()) {
            (stopped, Some(notice)) => {
                proposal_conflict_renewal_instruction(conflict, notice, stopped.as_deref())
            }
            (Some(instruction), None) => format!("{instruction}\n\n{PROPOSAL_CONFLICT_RETURN}"),
            (None, None) => proposal_conflict_clean_merge_instruction(&merged_cleanly),
        };

        let instruction_request = HostCommandRequest {
            request_id: conflict.operation_id.clone(),
            personal_takeover: None,
            deadline_unix_ms: request.deadline_unix_ms,
            durable_item: Some(format!(
                "{PROPOSAL_CONFLICT_INSTRUCTION_ITEM_PREFIX}{}",
                conflict.operation_id
            )),
            command: HostCommand::Instruction {
                text: instruction.clone(),
            },
        };
        let recorded = !matches!(
            self.host.durable_command(
                &self.core,
                instruction_request.item_scope(),
                &instruction_request.item_prefix(),
                &instruction_request.item(),
                StableCommandSpeaker::Instruction,
                &instruction,
            )?,
            StableUserOperation::Absent
        );
        let handover_id = proposal_conflict_handover_request_id(
            &self.host.session.workspace.identity,
            &conflict.operation_id,
        );
        let handed = self.handover_recorded(&handover_id)?;
        if recorded && (!self.core.agent.is_mixed() || handed) {
            return Ok("this chat already carries that delegated merge instruction".to_owned());
        }

        if self.core.agent.is_mixed() {
            self.end_wait_for_merge_manager_handoff()?;
        } else if let Err(error) = self
            .end_wait_for_merge_manager_handoff()
            .and_then(|()| self.ensure_agent_for_stopped_merge())
        {
            let stopped_anywhere = merges.iter().any(|(_, _, merge, _)| {
                matches!(
                    merge,
                    IncomingMerge::Conflicted { .. } | IncomingMerge::Refused { .. }
                )
            });
            if !stopped_anywhere {
                // If Git finished all merges cleanly, do not roll back on agent-start failure: the
                // merged commit is intact and simply awaits a gate check.
                self.host.session.refresh_workspace();
                self.revision = self.revision.wrapping_add(1).max(1);
                return Err(error).context(
                        "the delegated integration merged cleanly, but the chat's agent could not be started to check the merged commit; ask it to run make check, and the proposal returns to the merge queue once that passes",
                    );
            }
            let mut rolled_back = Ok(true);
            for (worktree, _, merge, before) in merges.iter().filter(|(_, _, merge, _)| {
                matches!(
                    merge,
                    IncomingMerge::Conflicted { .. } | IncomingMerge::Refused { .. }
                )
            }) {
                match self
                    .host
                    .session
                    .workspace
                    .git_places_for(worktree)
                    .and_then(|places| roll_back_stopped_merge(&places, merge, before))
                {
                    Ok(true) => {}
                    Ok(false) => {
                        if rolled_back.is_ok() {
                            rolled_back = Ok(false);
                        }
                    }
                    Err(error) => rolled_back = Err(error),
                }
            }
            self.host.session.refresh_workspace();
            self.revision = self.revision.wrapping_add(1).max(1);
            return Err(error).context(match rolled_back {
                    Ok(true) => {
                        "Git stopped in the delegated merge and the chat's agent could not be started, so that merge was undone for an automatic retry"
                    }
                    Ok(false) => {
                        "Git stopped in the delegated merge and the chat's agent could not be started; Git state this request did not create was preserved"
                    }
                    Err(_) => {
                        "Git stopped in the delegated merge, the chat's agent could not be started, and its exact rollback could not be confirmed"
                    }
                });
        }

        if !recorded {
            let instruction_reply = self.host.apply(&mut self.core, instruction_request);
            ensure!(
                matches!(instruction_reply,
                    HostCommandReply::Applied(ref outcome) | HostCommandReply::Replayed(ref outcome)
                        if outcome.accepted()),
                "the delegated merge stopped but its durable agent instruction was refused"
            );
        }

        if self.core.agent.is_mixed() {
            let handover = match self.handover_preparation.as_ref() {
                Some(fence) if fence.request_id == handover_id && fence.admits_retry(request) => {
                    fence.command.clone()
                }
                _ => self.mixed_handover_command(conflict.model)?,
            };
            let HostCommand::Handover { text, model, fed } = &handover else {
                unreachable!()
            };
            let handover_request = ChatHostWireRequest {
                personal_takeover: None,
                version: request.version,
                guardian_epoch: request.guardian_epoch.clone(),
                host_nonce: request.host_nonce.clone(),
                request_id: handover_id,
                deadline_unix_ms: request.deadline_unix_ms,
                command: ChatHostWireCommand::Handover {
                    text: text.clone(),
                    model: *model,
                    fed: *fed,
                },
            };
            match self.prepare_handover_from(&handover_request, &handover, request)? {
                HandoverPreparation::ProviderExitPending => {
                    bail!(MERGE_AGENT_STILL_WORKING)
                }
                HandoverPreparation::Ready => {}
            }
            let reply = self.host.apply_prepared_handover(
                &mut self.core,
                HostCommandRequest {
                    personal_takeover: None,
                    request_id: handover_request.request_id,
                    deadline_unix_ms: handover_request.deadline_unix_ms,
                    durable_item: None,
                    command: handover,
                },
                self.handover_preparation.as_ref(),
            );
            self.handover_preparation = None;
            ensure!(
                matches!(
                    reply,
                    HostCommandReply::Applied(ref outcome)
                        | HostCommandReply::Replayed(ref outcome)
                        if outcome.accepted()
                ),
                "the proposal conflict was recorded but its model handover was refused"
            );
        }
        self.host.session.refresh_workspace();
        self.revision = self.revision.wrapping_add(1).max(1);
        Ok("the proposal conflict is in this chat and its recorded model was started".to_owned())
    }

    /// Delivers a Merge Manager repair instruction idempotently: the request ID is used as the
    /// durable instruction ID and derives the handover ID, so retries after restarts or lost
    /// replies skip completed steps.
    pub(in crate::host::runtime) fn execute_merge_repair_instruction(
        &mut self,
        request: &ChatHostWireRequest,
        repair: &MergeRepairInstruction,
    ) -> Result<String> {
        if let Some(reason) = crate::coordination::quarantine_refusal(
            &self.host.session.ownership.store,
            &self.host.session.workspace.identity,
        ) {
            bail!(reason);
        }
        ensure!(
            request.request_id == repair.instruction_id,
            "a repair instruction must use its own identity as its request identity"
        );
        ensure!(
            self.core.agent.is_mixed(),
            "only a mixed chat carries a Merge Manager repair, because every model the repair \
             is handed to works in the same chat"
        );
        let text = merge_repair_instruction_text(repair);
        let item = format!(
            "{MERGE_REPAIR_INSTRUCTION_ITEM_PREFIX}{}",
            repair.instruction_id
        );
        let recorded = !matches!(
            self.host.durable_command(
                &self.core,
                HostCommandItemScope::Exact,
                &item,
                &item,
                StableCommandSpeaker::Instruction,
                &text,
            )?,
            StableUserOperation::Absent
        );
        let identity = self.host.session.workspace.identity.clone();
        let handover_request_id =
            merge_repair_handover_request_id(&identity, &repair.instruction_id);
        let handed = self.handover_recorded(&handover_request_id)?;
        if recorded && handed {
            return Ok("this chat already carries that repair instruction".to_owned());
        }
        // Passing repair can arrive while escalation waits for predecessor exit; reap predecessor
        // without starting unneeded model.
        if recorded && self.core.repair_concluded {
            ensure!(
                self.host.session.release_mixed_runner(&mut self.core)?,
                "{MERGE_AGENT_STILL_WORKING}"
            );
            self.handover_preparation = None;
            self.revision = self.revision.wrapping_add(1).max(1);
            return Ok("this chat's repair has already been handed back".to_owned());
        }
        ensure!(
            !agent_is_working(
                &self.core.status,
                self.core.background_tasks,
                self.core.live_subordinate_agents,
            ),
            "{MERGE_AGENT_STILL_WORKING}"
        );
        self.end_wait_for_merge_manager_handoff()?;
        self.open_merge_repair_worktrees(repair)?;
        if !recorded {
            if let Some(incoming) = repair.incoming_oid.as_deref() {
                let described = "the commit the Merge Manager's repair brings in";
                let places = self.host.session.workspace.git_places();
                let merge = merge_into_worktree(&places, incoming, described, &mut |text| {
                    self.core.apply_and_record(TranscriptRecord::System {
                        text,
                        at_unix_ms: None,
                    });
                })?;
                let _ = diagnostic_line(format!(
                    "mutator_merge_repair_merge chat={identity} operation={} outcome={} incoming={}\n",
                    repair.operation_id,
                    merge.diagnostic_name(),
                    short_oid(merge.incoming()),
                ));
                if matches!(merge, IncomingMerge::Merged { .. }) {
                    self.core.apply_and_record(TranscriptRecord::System {
                        text: format!(
                            "Merged {described} at {} into this chat's branch.",
                            short_oid(merge.incoming())
                        ),
                        at_unix_ms: None,
                    });
                }
                self.host.session.refresh_workspace();
            }
            for repository in &repair.repositories {
                let Some(target) = repository.target_oid.as_deref() else {
                    continue;
                };
                let app = self
                    .host
                    .session
                    .workspace
                    .app_worktree(&repository.name)
                    .with_context(|| {
                        format!(
                            "this chat has no worktree in {}, where the repair merges {}",
                            repository.name,
                            short_oid(target)
                        )
                    })?;
                let places = self.host.session.workspace.app_git_places(app)?;
                let described = format!(
                    "the commit the Merge Manager's repair brings into {}",
                    repository.name
                );
                let merge = merge_into_worktree(&places, target, &described, &mut |text| {
                    self.core.apply_and_record(TranscriptRecord::System {
                        text,
                        at_unix_ms: None,
                    });
                })?;
                let _ = diagnostic_line(format!(
                    "mutator_merge_repair_merge chat={identity} operation={} repository={} outcome={} incoming={}\n",
                    repair.operation_id,
                    repository.name,
                    merge.diagnostic_name(),
                    short_oid(merge.incoming()),
                ));
                if matches!(merge, IncomingMerge::Merged { .. }) {
                    self.core.apply_and_record(TranscriptRecord::System {
                        text: format!(
                            "Merged {described} at {} into this chat's {} worktree.",
                            short_oid(merge.incoming()),
                            repository.name
                        ),
                        at_unix_ms: None,
                    });
                }
                self.host.session.refresh_workspace();
            }
            // A chat that handed back an earlier repair's result carries the
            // next one the manager gives it.
            self.core.repair_concluded = false;
            let reply = self.host.apply(
                &mut self.core,
                HostCommandRequest {
                    personal_takeover: None,
                    request_id: repair.instruction_id.clone(),
                    deadline_unix_ms: request.deadline_unix_ms,
                    durable_item: Some(item),
                    command: HostCommand::Instruction { text },
                },
            );
            ensure!(
                matches!(
                    reply,
                    HostCommandReply::Applied(ref outcome)
                        | HostCommandReply::Replayed(ref outcome)
                        if outcome.accepted()
                ),
                "the repair instruction could not be recorded in this chat"
            );
        }
        if !handed {
            let handover = self.mixed_handover_command(repair.model)?;
            let HostCommand::Handover { text, model, fed } = &handover else {
                unreachable!()
            };
            let handover_request = ChatHostWireRequest {
                personal_takeover: None,
                version: request.version,
                guardian_epoch: request.guardian_epoch.clone(),
                host_nonce: request.host_nonce.clone(),
                request_id: handover_request_id,
                deadline_unix_ms: request.deadline_unix_ms,
                command: ChatHostWireCommand::Handover {
                    text: text.clone(),
                    model: *model,
                    fed: *fed,
                },
            };
            match self.prepare_handover_from(&handover_request, &handover, request)? {
                HandoverPreparation::ProviderExitPending => bail!(MERGE_AGENT_STILL_WORKING),
                HandoverPreparation::Ready => {}
            }
            let reply = self.host.apply(
                &mut self.core,
                HostCommandRequest {
                    personal_takeover: None,
                    request_id: handover_request.request_id,
                    deadline_unix_ms: handover_request.deadline_unix_ms,
                    durable_item: None,
                    command: handover,
                },
            );
            self.handover_preparation = None;
            ensure!(
                matches!(
                    reply,
                    HostCommandReply::Applied(ref outcome)
                        | HostCommandReply::Replayed(ref outcome)
                        if outcome.accepted()
                ),
                "the repair instruction was recorded but its model could not be handed the chat"
            );
        }
        self.host.session.refresh_workspace();
        self.revision = self.revision.wrapping_add(1).max(1);
        Ok(format!(
            "the Merge Manager's repair was handed to {} in this chat",
            repair.model.full_label()
        ))
    }

    /// Opens missing asset-repository worktrees at the repair's start before handover (needed when
    /// a continuing repair integration adds work in new repos); the window registers newly opened
    /// worktrees with the Merge Manager upon seeing them.
    fn open_merge_repair_worktrees(&mut self, repair: &MergeRepairInstruction) -> Result<()> {
        if repair.repositories.iter().all(|repository| {
            self.host
                .session
                .workspace
                .app_worktree(&repository.name)
                .is_some()
        }) {
            return Ok(());
        }
        let store = self.host.session.ownership.store.clone();
        let mut workspace = self.host.session.workspace.clone();
        let identity = workspace.identity.clone();
        let opened = workspace
            .open_repair_app_worktrees(&store, &repair.repositories)
            .context("open the worktrees the Merge Manager's repair works in")?;
        self.host.session.adopt_opened_worktree(workspace);
        for (repository, start) in &opened {
            self.core.apply_and_record(TranscriptRecord::System {
                text: format!(
                    "Opened this chat's worktree in {repository} for the Merge Manager's repair, \
                     at the repair's start there, {}.",
                    short_oid(start)
                ),
                at_unix_ms: None,
            });
            let _ = diagnostic_line(format!(
                "mutator_merge_repair_worktree_opened chat={identity} operation={} repository={repository}\n",
                repair.operation_id
            ));
        }
        // Every window shows the chat's worktrees; this one changed outside
        // them all.
        store.publish_chat_change(&identity);
        Ok(())
    }

    /// Whether the handover `request_id` names has already been made, which a
    /// mixed chat's roster remembers for every model it was handed to.
    fn handover_recorded(&self, request_id: &str) -> Result<bool> {
        let prefix = format!("{HOST_COMMAND_ITEM_NAMESPACE}{request_id}:");
        if self.host.session.roster.as_ref().is_some_and(|roster| {
            roster.members.iter().any(|member| {
                member
                    .last_handover
                    .as_deref()
                    .is_some_and(|handover| handover.starts_with(&prefix))
            })
        }) {
            return Ok(true);
        }
        // Admission transfers the obligation to the durable outbox before a
        // provider has taken it or the roster remembers it. A replacement
        // host must recognize that boundary as well.
        let found = self.host.session.ownership.store.read_chat_queued(&self.host.session.workspace.identity)?.iter().any(|message|
            matches!(message, crate::QueuedMessageRecord::Handover { item, .. } if item.starts_with(&prefix)));
        if found {
            self.host
                .session
                .ownership
                .store
                .ensure_sidecars_durable()?;
        }
        Ok(found)
    }

    /// Whether a Try press on this chat builds its preview's runtime rather
    /// than previewing: the exact accepted revision is a complete generation
    /// whose gate deferred that runtime. The press itself checks again.
    pub(in crate::host::runtime) fn try_builds_preview_first(&self) -> bool {
        self.host.session.preview_build_required()
    }

    /// Triggers a brokered release build (no tests, no client) via the Test Worker Pool in this
    /// chat's class and row when the gate deferred the preview runtime; launches no preview now,
    /// and snapshot re-offers Try once finished.
    pub(in crate::host::runtime) fn start_preview_build(&mut self) -> Result<String> {
        if let Some(reason) = crate::coordination::quarantine_refusal(
            &self.host.session.ownership.store,
            &self.host.session.workspace.identity,
        ) {
            bail!(reason);
        }
        self.host.session.refresh_workspace();
        ensure!(
            self.candidate_action(CandidateRequest::Ordinary) == Some(CandidateAction::Try),
            "the exact workspace no longer offers {}",
            CandidateAction::Try.label()
        );
        ensure!(
            self.host.session.preview_build_required(),
            "this version's runtime is already built: Try this version previews it"
        );
        let attempt = self.host.session.build_broker.start_unattended(
            crate::AuthenticatedBuildRequest::plain(crate::BuildRequestKind::PreviewBuild),
        )?;
        Ok(format!("preview-build {attempt}"))
    }

    pub(in crate::host::runtime) fn execute_candidate(
        &mut self,
        action: CandidateAction,
        merge_manager_socket: Option<&Path>,
        request: CandidateRequest,
        repair_operation: Option<&str>,
    ) -> Result<String> {
        let received = seeddesk_core::clock::measurement();
        let result = self.execute_candidate_steps(
            action,
            merge_manager_socket,
            request,
            repair_operation,
            received,
        );
        if action == CandidateAction::Try {
            report_preview_step(
                &self.host.session.workspace.identity,
                PreviewStep::Finished,
                received,
                result.is_ok(),
            );
        }
        result
    }

    fn execute_candidate_steps(
        &mut self,
        action: CandidateAction,
        merge_manager_socket: Option<&Path>,
        request: CandidateRequest,
        repair_operation: Option<&str>,
        received: Instant,
    ) -> Result<String> {
        if let Some(reason) = crate::coordination::quarantine_refusal(
            &self.host.session.ownership.store,
            &self.host.session.workspace.identity,
        ) {
            bail!(reason);
        }
        // Single workspace inspection for the press: all decisions come from this snapshot, and
        // only HEAD and worktree cleanliness are re-checked right before activation.
        self.host.session.refresh_workspace();
        let assessment = self.host.session.workspace_assessment.clone();
        if request == CandidateRequest::AutomaticMerge {
            let store = &self.host.session.ownership.store;
            let stops = seeddesk_workflow::preview_closure::root_code_stops_automatic_merges(
                &store.shared_state_directory,
            );
            if let Some(reason) = assessment.root_code_changes.automatic_merge_refusal(stops) {
                let identity = &self.host.session.workspace.identity;
                store.write_chat_auto_merge(identity, false)?;
                crate::flake_hunt::leave_automatic(
                    &store.shared_state_directory,
                    identity,
                    Some(reason.clone()),
                )?;
                bail!("Auto merge stopped. {reason}");
            }
        }
        if action != CandidateAction::CancelMerge {
            ensure!(
                self.candidate_action(request) == Some(action),
                "the exact workspace no longer offers {}",
                action.label()
            );
        }
        let result = match action {
            CandidateAction::Try => {
                let bundle = matches!(
                    crate::chat_preview_scope_of(&self.host.session.workspace, &assessment)?,
                    seeddesk_core::repository_apps::PreviewScope::Bundle
                );
                let _source_lease = bundle
                    .then(seeddesk_core::generation_bundle::lifetime::CatalogLease::current)
                    .transpose()?;
                report_preview_step(
                    &self.host.session.workspace.identity,
                    PreviewStep::Checked,
                    received,
                    true,
                );
                // Bundle Try always republishes artifacts (disposable cache) so failed-activation
                // retries work; Approve only confirms active snapshot.
                if bundle || self.host.session.candidate.is_none() {
                    self.host.session.candidate = Some(prepare_preview_candidate(
                        &self.host.session.workspace,
                        &self.host.session.build_broker,
                        &assessment,
                        &self.trusted_controller,
                    )?);
                }
                let candidate = self
                    .host
                    .session
                    .candidate
                    .as_mut()
                    .context("the prepared candidate disappeared")?;
                let candidate_id = candidate
                    .candidate_id
                    .clone()
                    .context("the prepared candidate has no preview identity")?;
                let workspace = &self.host.session.workspace;
                let started = seeddesk_core::clock::measurement();
                let activated = activate_prepared_preview(
                    &self.trusted_controller,
                    workspace,
                    self.host
                        .session
                        .build_broker
                        .build_state()
                        .protected_artifacts
                        .as_ref()
                        .context("the accepted preview artifacts disappeared")?,
                    &assessment,
                    &candidate_id,
                    &candidate.revision_oid,
                );
                report_preview_step(
                    &workspace.identity,
                    PreviewStep::Activated,
                    started,
                    activated.is_ok(),
                );
                let activation = activated?;
                candidate.previewed = true;
                candidate.activation_token = Some(activation.token);
                candidate.activation_build_id = Some(activation.build_id);
                format!("Preview {candidate_id} is active. Super+W still reloads the canonical checkout.")
            }
            CandidateAction::Approve
            | CandidateAction::MergeDocumentation
            | CandidateAction::MergeUnreviewed => {
                let socket =
                    merge_manager_socket.context("the merge-manager interface is unavailable")?;
                if action == CandidateAction::MergeUnreviewed
                    && self.host.session.candidate.is_none()
                {
                    self.host.session.candidate = Some(freeze_unreviewed_candidate(
                        &self.host.session.workspace,
                        &self.host.session.build_broker,
                        &assessment,
                        request,
                    )?);
                }
                if action == CandidateAction::MergeDocumentation
                    && self.host.session.candidate.is_none()
                {
                    self.host.session.candidate = Some(freeze_documentation_candidate(
                        &self.host.session.workspace,
                        &self.host.session.build_broker,
                        &assessment,
                    )?);
                }
                let candidate = self
                    .host
                    .session
                    .candidate
                    .clone()
                    .context("the exact candidate disappeared")?;
                let authorization = match action {
                    CandidateAction::Approve => CandidateApprovalAuthorization::Preview {
                        controller: self.trusted_controller.clone(),
                        candidate_id: candidate
                            .candidate_id
                            .clone()
                            .context("the preview has no candidate identity")?,
                        activation_token: candidate
                            .activation_token
                            .clone()
                            .context("the preview is no longer active")?,
                        build_id: candidate
                            .activation_build_id
                            .clone()
                            .context("the preview is no longer active")?,
                    },
                    CandidateAction::MergeDocumentation => {
                        CandidateApprovalAuthorization::DocumentationAcceptance
                    }
                    // Approval evidence for `MergeUnreviewed` depends on the refreshed workspace,
                    // not the press: stable-boundary ranges have no preview, while
                    // skipped/unpreviewable/auto-merged previewable ranges are approved untested
                    // against the same attestation and remain previewable to the merge manager.
                    CandidateAction::MergeUnreviewed => {
                        if matches!(
                            self.host.session.workspace_assessment.eligibility,
                            HotReloadEligibility::PreviewIncompatible { .. }
                                | HotReloadEligibility::PreviewUnavailable { .. }
                                | HotReloadEligibility::HotReloadable
                        ) {
                            CandidateApprovalAuthorization::ForcedBuildAttestation
                        } else {
                            CandidateApprovalAuthorization::BuildAttestation
                        }
                    }
                    CandidateAction::Try
                    | CandidateAction::UseAsMergeRepair
                    | CandidateAction::CancelMerge
                    | CandidateAction::MergeSubmitted => unreachable!(),
                };
                let approval = complete_candidate_approval(CandidateApprovalRequest {
                    automatic: request == CandidateRequest::AutomaticMerge,
                    socket_path: socket.to_owned(),
                    workspace: self.host.session.workspace.clone(),
                    model: self
                        .core
                        .repair_model()
                        .context("the chat has no recorded model author")?,
                    title: self
                        .core
                        .spoken_title
                        .clone()
                        .unwrap_or_else(|| crate::UNNAMED_PROPOSAL_TITLE.to_owned()),
                    candidate,
                    authorization,
                });
                let current = self
                    .host
                    .session
                    .candidate
                    .as_mut()
                    .context("the candidate changed during approval")?;
                ensure!(
                    current.revision_oid == approval.revision_oid
                        && current.candidate_id == approval.candidate_id
                        && current.activation_token == approval.activation_token,
                    "the candidate changed during approval"
                );
                if let Some(proposal_id) = approval.proposal_id {
                    current.proposal_id = Some(proposal_id);
                }
                match approval.outcome {
                    Ok(()) => {
                        current.approved = true;
                        let proposal = current.proposal_id.as_deref().unwrap_or("proposal");
                        let outcome = if action == CandidateAction::Approve {
                            format!("Proposal {proposal} queued for background integration.")
                        } else if action == CandidateAction::MergeDocumentation {
                            format!("Documentation proposal {proposal} queued for background integration.")
                        } else if matches!(
                            self.host.session.workspace_assessment.eligibility,
                            HotReloadEligibility::HotReloadable
                        ) {
                            format!("Proposal {proposal} queued untested, without a live preview.")
                        } else {
                            format!("Proposal {proposal} queued untested; restart SeedDesk after it lands.")
                        };
                        let merged = current.proposal_id.clone();
                        self.retire_provider_wait_for_handover();
                        // A Keep Going offer still waiting names an earlier
                        // commit of this chat, or this very one, which this
                        // merge carries.
                        if let Err(error) = self.retire_kept_submission(socket, merged.as_deref()) {
                            let _ = diagnostic_line(format!(
                                "mutator_kept_submission_retire_failed chat={} reason={}\n",
                                self.host.session.workspace.identity,
                                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                            ));
                        }
                        outcome
                    }
                    Err(CandidateApprovalFailure::PreviewInactive(error)) => {
                        release_preview_activation(current);
                        bail!("the preview is no longer active: {error}")
                    }
                    Err(CandidateApprovalFailure::Submission(error)) => {
                        bail!("submit proposal: {error}")
                    }
                    Err(CandidateApprovalFailure::Approval(error)) => {
                        bail!("approve submitted proposal: {error}")
                    }
                }
            }
            CandidateAction::UseAsMergeRepair => {
                let socket =
                    merge_manager_socket.context("the merge-manager interface is unavailable")?;
                let binding = self
                    .core
                    .repair
                    .clone()
                    .context("this chat is not bound to a merge repair")?;
                let operation_id = repair_operation.unwrap_or(&binding.operation_id);
                let repaired_oid = self.host.session.workspace_assessment.head_oid.clone();
                accept_merge_repair_chat(
                    socket,
                    operation_id,
                    &self.host.session.workspace,
                    &self.host.session.workspace_assessment,
                    &repaired_oid,
                )?;
                self.core.repair_concluded = true;
                format!("Merge repair {} accepted.", short_oid(&repaired_oid))
            }
            // Approved through the Keep Going merge step, which a Keep Going
            // agent at work does not fence; the host never offers it here.
            CandidateAction::MergeSubmitted => {
                bail!("submitted Keep Going work is merged with its own press")
            }
            CandidateAction::CancelMerge => {
                if let Some(candidate) = self.host.session.candidate.as_mut() {
                    release_merge_approval(candidate);
                }
                "The queued merge was cancelled.".to_owned()
            }
        };
        self.revision = self.revision.wrapping_add(1).max(1);
        Ok(result)
    }
}

/// One merge a "merge the rest of the project in" press makes: into the
/// chat's SeedDesk worktree (`repository` is `None`) or one of its app
/// repository worktrees.
struct PlannedMerge {
    repository: Option<String>,
    worktree: std::path::PathBuf,
    described: String,
    incoming: String,
}

#[cfg(test)]
mod tests {
    use crate::host::runtime::test_support::*;
    use crate::tests_prelude::*;
    use crate::{AppWorktree, ChatStatus, Speaker};

    #[track_caller]
    fn conflicted_merge_rig(chat_id: u64, socket: &str) -> (HostTestRig, ChatHostWireRequest) {
        let mut rig = HostTestRig::mixed_socket(chat_id, socket);
        commit_file(
            rig.canonical_root(),
            "crates/seeddesk-desktop/src/main.rs",
            "fn main() { canonical() }\n",
            "canonical work",
        );
        commit_file(
            rig.worktree(),
            "crates/seeddesk-desktop/src/main.rs",
            "fn main() { chat() }\n",
            "chat work",
        );
        rig.runtime.core.push_user_message("Implement this work.");
        rig.runtime.core.status = ChatStatus::Ready;
        let request = rig.wire_request(
            "45454545-2323-4545-8787-454545454545",
            ChatHostWireCommand::Merge {
                source: MergeSource::Canonical,
            },
        );
        (rig, request)
    }

    #[test]
    fn merge_admission_precedes_mutation_and_keeps_outcome_text_after_expiry() {
        let (mut rig, request) = conflicted_merge_rig(815, "i-merge-admission.sock");
        let path = rig.worktree().to_path_buf();
        let branch = rig.runtime.host.session.workspace.branch.clone();
        let incoming = crate::existing_commit(rig.canonical_root(), "HEAD")
            .unwrap()
            .unwrap();
        let (app_temporary, asset_repository) = test_repository_with_providers();
        let app_base = crate::checkout_git_stdout(
            &asset_repository,
            &["symbolic-ref", "--short", "HEAD"],
            "read app base",
        )
        .unwrap()
        .trim()
        .to_owned();
        let app_start = crate::existing_commit(&asset_repository, "HEAD")
            .unwrap()
            .unwrap();
        let app_path = app_temporary.path().join("app-worktree");
        crate::checkout_git_stdout(
            &asset_repository,
            &["worktree", "add", "-b", &branch, app_path.to_str().unwrap()],
            "create second target",
        )
        .unwrap();
        commit_file(
            &asset_repository,
            "app-clean.txt",
            "clean incoming work\n",
            "clean app change",
        );
        rig.runtime
            .host
            .session
            .workspace
            .app_worktrees
            .push(AppWorktree {
                repository: "example-apps".into(),
                path: app_path.clone(),
                clone: asset_repository,
                private_git_directory: std::path::PathBuf::from(
                    test_git_stdout(
                        &app_path,
                        &["rev-parse", "--path-format=absolute", "--git-dir"],
                    )
                    .unwrap()
                    .trim(),
                ),
                base_branch: app_base,
                base_oid: app_start,
            });
        let mut intent_seen = None;
        rig.runtime
            .execute_merge_with_admission_boundary(
                &request,
                MergeSource::Canonical,
                |runtime, request, intent| {
                    request.deadline_unix_ms = 0;
                    let mut expired = intent.clone();
                    expired.deadline_unix_ms = 0;
                    assert!(matches!(
                        runtime.host.reserve(expired),
                        super::super::super::HostCommandReservation::Admitted(_)
                    ));
                    assert!(!test_git_status(
                        &path,
                        &["rev-parse", "--verify", "--quiet", "MERGE_HEAD"],
                    )
                    .unwrap());
                    intent_seen = Some(intent.clone());
                },
            )
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(app_path.join("app-clean.txt")).unwrap(),
            "clean incoming work\n"
        );
        assert!(
            test_git_status(&path, &["rev-parse", "--verify", "--quiet", "MERGE_HEAD"],).unwrap()
        );
        assert!(
            rig.runtime.host.session.runner.is_none(),
            "mixed chat needs no provider"
        );
        let expected = merge_instruction(
            &IncomingMerge::Conflicted {
                incoming,
                paths: vec!["crates/seeddesk-desktop/src/main.rs".into()],
            },
            &MergeSource::Canonical.describe(&rig.runtime.host.session.workspace.base_branch),
        )
        .unwrap();
        let instructions = rig
            .runtime
            .core
            .messages
            .iter()
            .filter(|message| message.speaker == Speaker::Instruction)
            .collect::<Vec<_>>();
        assert_eq!(instructions.len(), 1);
        assert_eq!(
            instructions[0].text, expected,
            "outcome wording is unchanged"
        );
        let log_before = std::fs::read(rig.store.log_path(&rig.identity)).unwrap();
        let mut replay = request;
        replay.deadline_unix_ms = 0;
        rig.runtime
            .execute_merge_with_admission_boundary(&replay, MergeSource::Canonical, |_, _, _| {
                panic!("replay cannot merge again")
            })
            .unwrap();
        assert_eq!(
            std::fs::read(rig.store.log_path(&rig.identity)).unwrap(),
            log_before
        );
        let mut intent = intent_seen.unwrap();
        intent.deadline_unix_ms = 0;
        assert!(matches!(
            rig.runtime.host.reserve(intent.clone()),
            super::super::super::HostCommandReservation::Settled(HostCommandReply::Replayed(_))
        ));
        intent.command = HostCommand::Instruction {
            text: "different merge intent".into(),
        };
        assert!(matches!(
            rig.runtime.host.reserve(intent),
            super::super::super::HostCommandReservation::Settled(HostCommandReply::Rejected(_))
        ));
    }

    #[test]
    fn an_unseen_expired_merge_refuses_before_git_or_outbox_changes() {
        let (mut rig, mut request) = conflicted_merge_rig(816, "i-expired-merge.sock");
        let path = rig.worktree().to_path_buf();
        let before = MergeWorktreeState::read_for_branch(
            &crate::chat_git_for_test(&path),
            &rig.runtime.host.session.workspace.branch,
        )
        .unwrap();
        let contents = std::fs::read(path.join("crates/seeddesk-desktop/src/main.rs")).unwrap();
        let index = test_git_stdout(&path, &["ls-files", "--stage"]).unwrap();
        request.deadline_unix_ms = 0;
        let error = rig
            .runtime
            .execute_merge_with_admission_boundary(&request, MergeSource::Canonical, |_, _, _| {
                panic!("unseen expired request never admits")
            })
            .unwrap_err();
        assert!(error.to_string().contains("expired"));
        assert_eq!(
            MergeWorktreeState::read_for_branch(
                &crate::chat_git_for_test(&path),
                &rig.runtime.host.session.workspace.branch
            )
            .unwrap(),
            before
        );
        assert_eq!(
            std::fs::read(path.join("crates/seeddesk-desktop/src/main.rs")).unwrap(),
            contents
        );
        assert_eq!(
            test_git_stdout(&path, &["ls-files", "--stage"]).unwrap(),
            index
        );
        assert!(rig.runtime.host.session.runner.is_none());
        assert_eq!(rig.runtime.host.session.durable_pending_message_count(), 0);
    }

    /// Keeps Try-press to a single workspace inspection (~20 Git processes each; inspecting 3 times
    /// stalls behind another checkout's gate mount lock).
    #[test]
    fn a_press_of_try_inspects_the_workspace_once() {
        use seeddesk_core::repository_apps::APP_PREVIEW_CATALOG_RELATIVE;

        let mut rig = HostTestRig::single_with(
            851,
            "51111111-2222-4333-8444-555555555555",
            "5123456789abcdef0123456789abcdef",
            "i-85-09abcdef.sock",
        );
        let worktree = rig.worktree().to_path_buf();
        let app = worktree.join("apps/first-app/src/main.rs");
        fs::create_dir_all(app.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(&app, "fn main() { println!(\"try me\"); }\n").unwrap();
        run_git(&worktree, &["add", "apps/first-app/src/main.rs"]);
        run_git(&worktree, &["commit", "-q", "-m", "change an app"]);
        let assessment = rig.runtime.host.session.workspace.inspect().unwrap();
        let scope = chat_preview_scope_of(&rig.runtime.host.session.workspace, &assessment)
            .unwrap()
            .gate_selection()
            .unwrap()
            .into_gate_scope()
            .unwrap();
        let payload = worktree.join("target/release/seeddesk-app-first-app");
        fs::create_dir_all(payload.parent().unwrap()).unwrap();
        seeddesk_test_seal::descriptors::write_executable(&payload, b"#!/bin/sh\nexit 0\n")
            .unwrap();
        let catalog = worktree.join(APP_PREVIEW_CATALOG_RELATIVE);
        fs::create_dir_all(catalog.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(&catalog, "fixture catalog").unwrap();
        let handoff = BuildArtifactHandoff::with_publication(
            ProtectedArtifactDirectory::new().unwrap(),
            ArtifactHandoffKind::Accepted,
        )
        .unwrap();
        let receipt = freeze_build_artifacts(
            &rig.runtime.host.session.workspace,
            &assessment.head_oid,
            &scope,
            &handoff,
        )
        .unwrap();
        {
            let mut state = rig
                .runtime
                .host
                .session
                .build_broker
                .build_state
                .lock()
                .unwrap();
            state.attestation = Some(receipt);
            state.protected_artifacts = Some(handoff.publication.clone());
            state.revision = state.revision.wrapping_add(1);
        }
        let (controller, runs) = fake_activating_controller(rig.temporary.path());
        rig.runtime.trusted_controller = controller;
        rig.runtime.core.status = ChatStatus::Ready;
        rig.runtime.host.session.refresh_workspace();
        assert_eq!(
            rig.runtime.candidate_action(CandidateRequest::Ordinary),
            Some(CandidateAction::Try)
        );

        let before = inspections::of(&worktree);
        let answer = rig
            .runtime
            .execute_candidate(CandidateAction::Try, None, CandidateRequest::Ordinary, None)
            .unwrap();

        assert_eq!(
            inspections::of(&worktree) - before,
            1,
            "a press inspects the workspace once"
        );
        assert!(answer.contains("is active"), "{answer}");
        assert_eq!(controller_runs(&runs), 1);
        let candidate = rig.runtime.host.session.candidate.as_ref().unwrap();
        assert_eq!(candidate.revision_oid, assessment.head_oid);
        assert!(candidate.previewed);
    }

    #[test]
    fn app_merge_planning_reads_clone_through_agent_repository_and_starts_no_marker() {
        let (mut rig, request) = conflicted_merge_rig(829, "i-merge-app-strict.sock");
        let fixture = AgentGitFixture::new();
        let app_clone = fixture.root.join("repository");
        // Advance the app's base branch cleanly on the clone.
        agent_git_write(&app_clone.join("incoming.txt"), b"from clone\n");
        agent_git_setup_git(&app_clone, &["add", "incoming.txt"]);
        agent_git_setup_git(&app_clone, &["commit", "--quiet", "-m", "incoming app"]);
        let incoming_app = agent_git_setup_git(&app_clone, &["rev-parse", "HEAD"]);
        // Also publish a Merge Manager integration ref pointing at `incoming_app`
        // (and on SeedDesk's canonical checkout so MergeSource::Integration resolves).
        run_git(
            rig.canonical_root(),
            &[
                "update-ref",
                "refs/seeddesk/merge-manager/integration",
                "HEAD",
            ],
        );
        let integration_ref = seeddesk_asset_repositories::landing::integration_reference(
            &seeddesk_asset_repositories::landing::manager_key(
                &rig.runtime.host.session.workspace.common_git_directory,
            ),
        );
        agent_git_setup_git(&app_clone, &["update-ref", &integration_ref, &incoming_app]);

        // Shape 1: app worktree holds the fixture's staged nested repository with markers.
        let app_private = fixture.tree().private_path().to_path_buf();
        rig.runtime
            .host
            .session
            .workspace
            .app_worktrees
            .push(AppWorktree {
                repository: "our-apps".into(),
                path: fixture.worktree.clone(),
                clone: app_clone.clone(),
                private_git_directory: app_private,
                base_branch: "main".into(),
                base_oid: fixture.head.clone(),
            });
        // Make the chat's branch name match `fixture.worktree` ("chat").
        let original_branch = rig.runtime.host.session.workspace.branch.clone();
        agent_git_setup_git(&app_clone, &["branch", "-m", "chat", &original_branch]);

        let mut planned_incomings = Vec::new();
        rig.runtime
            .execute_merge_with_admission_boundary(
                &request,
                MergeSource::Integration,
                |_runtime, _request, intent| {
                    if let HostCommand::Instruction { text } = &intent.command {
                        planned_incomings.push(text.clone());
                    }
                },
            )
            .unwrap();
        assert!(
            planned_incomings
                .iter()
                .any(|text| text.contains(&incoming_app)),
            "planned merge must include the clone's integration commit: {planned_incomings:?}"
        );
        assert_eq!(
            std::fs::read_to_string(fixture.worktree.join("incoming.txt")).unwrap(),
            "from clone\n"
        );
        fixture.assert_no_marker("merge planning/execution with staged nested repo");

        // Shape 2: app worktree's .git replaced to point to a test-made rogue repo.
        let guard = WorktreeMarkerGuard::new();
        let rogue = guard.make_rogue_repo("rogue-merge-app");
        guard.replace_pointer(&fixture.worktree, &rogue);
        let second_request = rig.wire_request(
            "merge-app-rogue-2",
            ChatHostWireCommand::Merge {
                source: MergeSource::Canonical,
            },
        );
        assert!(rig
            .runtime
            .execute_merge_with_admission_boundary(
                &second_request,
                MergeSource::Canonical,
                |_, _, _| {}
            )
            .is_err());
        guard.assert_no_marker("merge planning with replaced app .git");
        fixture.assert_no_marker("merge planning fixture with replaced app .git");
    }
}
