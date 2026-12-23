//! An automatic repair is carried out by a Mutator chat.
//!
//! The manager decides what needs repairing, which model is handed it, and
//! whether the result may be taken; the chat does the work, exactly as any
//! other chat does. While a repair is pending the manager's own scratch
//! checkout stays clean at the repair's base, so nothing the chat does can
//! reach the integration until the manager has classified it.

use super::*;

pub(super) fn repair_chat_phase(repair: &RepairRecord, state: &PersistentState) -> ManagerPhase {
    let validation_output_path = (repair.operation == GitOperationKind::ValidationFailure)
        .then(|| {
            state
                .integration
                .validation
                .as_ref()
                .filter(|validation| validation.oid == repair.before_oid)
                .map(|validation| validation.output_path.clone())
        })
        .flatten();
    ManagerPhase::RepairingInChat {
        operation_id: repair.operation_id.clone(),
        operation: repair.operation,
        proposal_id: repair.proposal_id.clone(),
        base_oid: repair.before_oid.clone(),
        incoming_oid: repair_incoming_oid(repair).map(ToOwned::to_owned),
        validation_output_path,
        model: repair.model,
        attempt: repair.attempt,
        instruction_id: repair.instruction_id.clone(),
        notice: repair.notice.clone(),
        repair_chat: repair.repair_chat.clone(),
        repositories: repair.repositories.clone(),
    }
}

/// The commit a synchronization conflict's chat merges into the repair's
/// base, or `None` for a validation repair, which has nothing to merge, and
/// for an asset repository's conflict, which merges nothing of SeedDesk's.
pub(super) fn repair_incoming_oid(repair: &RepairRecord) -> Option<&str> {
    (!matches!(
        repair.operation,
        GitOperationKind::ValidationFailure
            | GitOperationKind::MergeRepository
            | GitOperationKind::DeclinedDependencyLanding
    ))
    .then_some(repair.target_oid.as_str())
}

pub(super) fn set_repair_chat_phase_locked(
    shared: &Shared,
    state: &mut RuntimeState,
    operation_id: &str,
) -> Result<bool> {
    let phase = repair_chat_phase(
        find_repair(&state.persistent.repairs, operation_id)?,
        &state.persistent,
    );
    shared.set_phase_locked(state, phase)
}

/// Runs one worker pass on a chat-owned repair: restores scratch to the repair base and checks
/// provider/capacity before publishing an unissued instruction; thereafter the manager only answers
/// Mutator actions.
pub(super) fn reconcile_repair_chat(shared: &Shared) -> Result<bool> {
    reconcile_repair_chat_with(shared, prepare_repair_model_for_launch)
}

pub(super) fn reconcile_repair_chat_with(
    shared: &Shared,
    prepare: impl FnOnce(&Shared, &str) -> Result<RepairLaunchPreparation>,
) -> Result<bool> {
    let operation_id = match &shared.lock_state()?.persistent.phase {
        ManagerPhase::RepairingInChat { operation_id, .. } => operation_id.clone(),
        _ => return Ok(false),
    };
    if !pending_validation_repair_source_is_current(shared, &operation_id)? {
        return Ok(false);
    }
    {
        let _git_guard = shared
            .git_operation
            .lock()
            .map_err(|_| anyhow!("merge-manager Git lock was poisoned"))?;
        restore_repair_base_locked(shared, &operation_id)?;
    }
    let (published, is_declined_dependency_landing) = {
        let state = shared.lock_state()?;
        let repair = find_repair(&state.persistent.repairs, &operation_id)?;
        if repair.status != RepairStatus::AwaitingEdits {
            bail!("the repair with its chat is no longer awaiting a result");
        }
        (
            repair.instruction_id.is_some(),
            repair.operation == GitOperationKind::DeclinedDependencyLanding,
        )
    };
    if published || is_declined_dependency_landing {
        // A declined dependency landing opens a repair chat for the person with
        // no automatic instruction and no model started.
        return Ok(false);
    }
    // Providers the person enabled decide which model can run; only choices
    // that cannot be read at all stop the repair.
    if let Err(error) = enabled_providers(shared) {
        shared.block(format!("{error:#}"), PROVIDER_SETTINGS_RECOVERY)?;
        return Ok(false);
    }
    if matches!(
        prepare(shared, &operation_id)?,
        RepairLaunchPreparation::WaitingForCapacity
    ) {
        return Ok(true);
    }
    {
        let mut state = shared.lock_state()?;
        let repair = find_repair(&state.persistent.repairs, &operation_id)?;
        ensure!(
            repair
                .model
                .backend()
                .map(RecordedRepairBackend::from_active)
                == Some(repair.backend),
            "durable repair model and backend disagree"
        );
        if repair.instruction_id.is_some() {
            return Ok(false);
        }
        // A provider disabled since the launch check leaves the instruction
        // unpublished: the next pass moves the repair to a model whose
        // provider is enabled.
        let enabled = enabled_providers(shared)?;
        if !repair
            .backend
            .active()
            .is_some_and(|backend| enabled.contains(&backend))
        {
            return Ok(true);
        }
        // Keep the record locked from the exact backend check through publication.
        // A refusal the previous model left unanswered is the next one's to put right.
        let notice = repair.notice.clone();
        publish_repair_instruction_locked(shared, &mut state, &operation_id, notice, true)?;
    }
    shared.changed.notify_all();
    Ok(true)
}

/// Resets the private scratch checkout (HEAD, integration ref, clean state) to the repair base;
/// normally a no-op while a chat owns the repair, except after an aborted conflict or a legacy
/// in-checkout repair.
pub(super) fn restore_repair_base_locked(shared: &Shared, operation_id: &str) -> Result<()> {
    require_manager_scratch_identity(shared)?;
    let repair = find_repair(&shared.lock_state()?.persistent.repairs, operation_id)?.clone();
    let scratch = &shared.paths.scratch_worktree;
    for operation in [
        GitOperationKind::MergeCanonical,
        GitOperationKind::RebaseCanonical,
        GitOperationKind::RebaseProposal,
    ] {
        abort_operation_if_present(scratch, operation)?;
    }
    let head = git_stdout(scratch, ["rev-parse", "HEAD"])?;
    let reference = git_stdout(
        &shared.paths.repository_root,
        ["rev-parse", INTEGRATION_REFERENCE],
    )?;
    if head != repair.before_oid || reference != repair.before_oid || !worktree_is_clean(scratch)? {
        reset_scratch_to_locked(shared, &repair.before_oid)?;
    }
    Ok(())
}

/// Give the repair's chat a new instruction: for a newly chosen model when
/// `new_attempt`, or for the same model with `notice` explaining why its last
/// result was not taken.
pub(super) fn publish_repair_instruction_locked(
    shared: &Shared,
    state: &mut RuntimeState,
    operation_id: &str,
    notice: Option<String>,
    new_attempt: bool,
) -> Result<()> {
    let repair = find_repair_mut(&mut state.persistent.repairs, operation_id)?;
    if repair.status != RepairStatus::AwaitingEdits {
        bail!("only a repair awaiting a result can be given an instruction");
    }
    if new_attempt {
        repair.attempt = repair.attempt.saturating_add(1);
        repair.returned_results = 0;
    } else {
        repair.returned_results = repair.returned_results.saturating_add(1);
    }
    let instruction_id = Uuid::new_v4().to_string();
    repair.instruction_id = Some(instruction_id.clone());
    repair.notice = notice.as_deref().map(bounded);
    let event = ManagerEventKind::RepairDelegated {
        operation_id: operation_id.to_owned(),
        model: repair.model,
        attempt: repair.attempt,
        instruction_id,
        notice: repair.notice.clone(),
    };
    set_repair_chat_phase_locked(shared, state, operation_id)?;
    shared.record_event_locked(state, event)?;
    Ok(())
}

/// Binds a repair to its Mutator chat at the exact repair base; the binding is sticky and can only
/// be replaced if the bound chat's worktree was deleted or archived.
#[cfg(test)]
pub(super) fn register_repair_chat(
    shared: &Shared,
    operation_id: &str,
    chat_id: &str,
    worktree: &Path,
    base_oid: &str,
) -> Result<ActionResult> {
    register_repair_chat_with_repositories(shared, operation_id, chat_id, worktree, base_oid, &[])
}

/// Registers or extends a repair chat's app-repository worktrees. Re-registration validates only
/// newly added repository worktrees at their repair starts, not already-bound worktrees where the
/// chat may have since advanced.
pub(super) fn register_repair_chat_with_repositories(
    shared: &Shared,
    operation_id: &str,
    chat_id: &str,
    worktree: &Path,
    base_oid: &str,
    repositories: &[RepositoryWorktree],
) -> Result<ActionResult> {
    validate_label(chat_id, "repair chat id")?;
    if !worktree.is_absolute() {
        bail!("repair chat worktree must be absolute");
    }
    let base_oid = normalize_commit_oid(&shared.paths.repository_root, base_oid)?;
    let worktree = canonical_existing(worktree)?;
    let tree = open_chat_worktree(&shared.paths.git_common_directory, &worktree)?;
    let repair = find_repair(&shared.lock_state()?.persistent.repairs, operation_id)?.clone();
    let bound = repair
        .repair_chat
        .clone()
        .filter(|existing| existing.chat_id == chat_id && existing.worktree == worktree);
    let (binding, joined) = match &bound {
        Some(existing) => {
            let checked = check_added_repair_worktrees(shared, &repair, existing, repositories)?;
            (
                RepairChatBinding {
                    repositories: checked.worktrees,
                    ..existing.clone()
                },
                checked.joined,
            )
        }
        None => {
            require_agent_worktree_clean(&tree, "new repair chat worktree")?;
            let head = agent_head(&tree)?;
            if head != base_oid {
                bail!("repair chat worktree is at {head}, not requested base {base_oid}");
            }
            let checked = check_registered_repair_worktrees(shared, &repair, repositories)?;
            (
                RepairChatBinding {
                    chat_id: chat_id.to_owned(),
                    worktree,
                    base_oid: base_oid.clone(),
                    repositories: checked.worktrees,
                },
                checked.joined,
            )
        }
    };
    let added = binding
        .repositories
        .iter()
        .filter(|worktree| {
            bound
                .as_ref()
                .is_some_and(|existing| !existing.repositories.contains(worktree))
        })
        .map(|worktree| worktree.name.clone())
        .collect::<Vec<_>>();
    {
        let mut state = shared.lock_state()?;
        if !matches!(
            &state.persistent.phase,
            ManagerPhase::RepairingInChat { operation_id: current, .. } if current == operation_id
        ) {
            bail!("the merge manager is not waiting for a chat to carry this repair");
        }
        let repair = find_repair_mut(&mut state.persistent.repairs, operation_id)?;
        if repair.status != RepairStatus::AwaitingEdits {
            bail!("the repair is no longer awaiting a result");
        }
        if base_oid != repair.before_oid {
            bail!(
                "repair chat starts at {base_oid}, not at the repair's exact base {}",
                repair.before_oid
            );
        }
        match &repair.repair_chat {
            Some(existing) if *existing == binding => {
                return Ok((
                    repair.proposal_id.clone(),
                    Some(operation_id.to_owned()),
                    "the repair chat was already bound to this repair".to_owned(),
                ));
            }
            current if bound.is_some() && *current != bound => {
                bail!(
                    "the repair chat registered again while this registration was checked; \
                     register it once more"
                );
            }
            Some(existing)
                if existing.worktree.is_dir()
                    && (existing.chat_id != binding.chat_id
                        || existing.worktree != binding.worktree) =>
            {
                bail!("a different Mutator chat is already carrying this repair");
            }
            _ => {}
        }
        for part in joined {
            match repair
                .repositories
                .iter()
                .find(|known| known.name == part.name)
            {
                Some(known) if known.before_oid == part.before_oid => {}
                Some(_) => bail!(
                    "the repair's start in {} moved while this registration was checked; \
                     register it once more",
                    part.name
                ),
                None => repair.repositories.push(part),
            }
        }
        repair.repair_chat = Some(binding);
        set_repair_chat_phase_locked(shared, &mut state, operation_id)?;
        let event = if bound.is_some() {
            ManagerEventKind::Diagnostic {
                message: format!(
                    "the chat carrying repair {operation_id} registered its worktree in {}",
                    added.join(", ")
                ),
            }
        } else {
            ManagerEventKind::RepairChatBound {
                operation_id: operation_id.to_owned(),
                chat_id: chat_id.to_owned(),
            }
        };
        shared.record_event_locked(&mut state, event)?;
    }
    shared.changed.notify_all();
    Ok((
        None,
        Some(operation_id.to_owned()),
        if bound.is_some() {
            format!(
                "the Mutator chat carrying this repair works in {} too",
                added.join(", ")
            )
        } else {
            "the Mutator chat now carries this repair".to_owned()
        },
    ))
}

/// Handles host notice that an un-delivered instruction was refused: verifies identity and provider
/// state, withdrawing the instruction and advancing to an enabled provider's model without counting
/// a failed attempt.
pub(super) fn repair_provider_refused(
    shared: &Shared,
    operation_id: &str,
    chat_id: &str,
    instruction_id: &str,
) -> Result<ActionResult> {
    let mut state = shared.lock_state()?;
    let repair = find_repair(&state.persistent.repairs, operation_id)?;
    let current = matches!(&state.persistent.phase, ManagerPhase::RepairingInChat { operation_id: op, instruction_id: Some(id), .. } if op == operation_id && id == instruction_id)
        && repair.status == RepairStatus::AwaitingEdits
        && repair.instruction_id.as_deref() == Some(instruction_id)
        && repair
            .repair_chat
            .as_ref()
            .is_some_and(|binding| binding.chat_id == chat_id);
    let proposal = repair.proposal_id.clone();
    if !current {
        return Ok((
            proposal,
            Some(operation_id.to_owned()),
            "that instruction is no longer the repair's current one".to_owned(),
        ));
    }
    ensure!(
        repair.model.recorded_backend() == Some(repair.backend),
        "durable repair model and backend disagree"
    );
    let enabled = match enabled_providers(shared) {
        Ok(enabled) => enabled,
        Err(error) => {
            let reason = bounded(&format!("{error:#}"));
            let recovery = bounded(PROVIDER_SETTINGS_RECOVERY);
            shared.set_phase_locked(
                &mut state,
                ManagerPhase::Blocked {
                    reason: reason.clone(),
                    recovery: recovery.clone(),
                },
            )?;
            shared
                .record_event_locked(&mut state, ManagerEventKind::Blocked { reason, recovery })?;
            drop(state);
            shared.changed.notify_all();
            return Ok((
                proposal,
                Some(operation_id.to_owned()),
                "the repair's provider choices could not be read".to_owned(),
            ));
        }
    };
    if repair
        .backend
        .active()
        .is_some_and(|backend| enabled.contains(&backend))
    {
        return Ok((
            proposal,
            Some(operation_id.to_owned()),
            "the repair's provider is enabled".to_owned(),
        ));
    }
    let repair = find_repair_mut(&mut state.persistent.repairs, operation_id)?;
    repair.instruction_id = None;
    repair.notice = None;
    set_repair_chat_phase_locked(shared, &mut state, operation_id)?;
    drop(state);
    shared.changed.notify_all();
    prepare_repair_model_for_launch(shared, operation_id)?;
    Ok((
        proposal,
        Some(operation_id.to_owned()),
        "the repair moves on to a model whose provider is enabled".to_owned(),
    ))
}

/// The repair chat's agent came to rest after `instruction_id` without a
/// result; hand the repair to the next model in the same chat.
pub(super) fn end_repair_chat_attempt(
    shared: &Shared,
    operation_id: &str,
    chat_id: &str,
    instruction_id: &str,
) -> Result<ActionResult> {
    let (model, attempt) = {
        let mut state = shared.lock_state()?;
        let current = matches!(
            &state.persistent.phase,
            ManagerPhase::RepairingInChat {
                operation_id: current,
                instruction_id: Some(current_instruction),
                ..
            } if current == operation_id && current_instruction == instruction_id
        );
        let repair = find_repair(&state.persistent.repairs, operation_id)?;
        if !current || repair.status != RepairStatus::AwaitingEdits {
            return Ok((
                repair.proposal_id.clone(),
                Some(operation_id.to_owned()),
                "that instruction is no longer the repair's current one".to_owned(),
            ));
        }
        if repair
            .repair_chat
            .as_ref()
            .is_none_or(|binding| binding.chat_id != chat_id)
        {
            bail!("a different Mutator chat is carrying this repair");
        }
        let (model, attempt) = (repair.model, repair.attempt);
        shared.record_event_locked(
            &mut state,
            ManagerEventKind::RepairChatAttemptEnded {
                operation_id: operation_id.to_owned(),
                model,
                attempt,
            },
        )?;
        (model, attempt)
    };
    advance_repair_after_failure(
        shared,
        operation_id,
        model,
        &format!(
            "{} came to rest on attempt {attempt} without a result the manager could take",
            model.label()
        ),
    )?;
    Ok((
        None,
        Some(operation_id.to_owned()),
        "the repair moves on to the next model in the same chat".to_owned(),
    ))
}

/// How often one model is told why its result was not taken. Its next result
/// that cannot be taken either hands the repair to the next model.
pub(super) const MAX_RESULTS_RETURNED_TO_ONE_MODEL: u32 = 2;

enum RepairChatResult {
    /// The commit was taken: it is the integration now, or waits for a
    /// person's decision about the paths it changed.
    Taken(String),
    /// The commit cannot be taken; the chat is told why and keeps the repair.
    Returned(String),
}

/// Accepts the bound repair chat's commit: Mutator submits while the repair is with the chat,
/// whereas once awaiting user decision only the user's press can submit a newer commit, which also
/// counts as the decision.
#[cfg(test)]
pub(super) fn accept_repair_chat(
    shared: &Shared,
    operation_id: &str,
    chat_id: &str,
    expected_repaired_oid: &str,
) -> Result<ActionResult> {
    accept_repair_chat_with_repositories(shared, operation_id, chat_id, expected_repaired_oid, &[])
}

pub(super) fn accept_repair_chat_with_repositories(
    shared: &Shared,
    operation_id: &str,
    chat_id: &str,
    expected_repaired_oid: &str,
    expected_repositories: &[RepositoryCommit],
) -> Result<ActionResult> {
    validate_label(chat_id, "repair chat id")?;
    let expected_repaired_oid =
        normalize_commit_oid(&shared.paths.repository_root, expected_repaired_oid)?;
    let _git_guard = shared
        .git_operation
        .lock()
        .map_err(|_| anyhow!("merge-manager Git lock was poisoned"))?;
    let deciding = matches!(
        shared.lock_state()?.persistent.phase,
        ManagerPhase::AwaitingUnexpectedRepairDecision { .. }
    );
    if deciding {
        return accept_decided_repair_chat_locked(
            shared,
            operation_id,
            chat_id,
            &expected_repaired_oid,
            expected_repositories,
        );
    }
    let (proposal_id, operation) = {
        let state = shared.lock_state()?;
        let repair = find_repair(&state.persistent.repairs, operation_id)?;
        (repair.proposal_id.clone(), repair.operation)
    };
    let message = match take_repair_chat_result_locked(
        shared,
        operation_id,
        chat_id,
        &expected_repaired_oid,
        expected_repositories,
    )? {
        RepairChatResult::Taken(message) => {
            shared.wake("repair chat result taken")?;
            message
        }
        RepairChatResult::Returned(reason) => {
            if operation == GitOperationKind::DeclinedDependencyLanding {
                // A declined dependency landing has no automatic agent loop;
                // answer the person's press directly with the reason.
                bail!("{reason}");
            }
            let used_up = {
                let mut state = shared.lock_state()?;
                let repair = find_repair(&state.persistent.repairs, operation_id)?;
                if repair.returned_results >= MAX_RESULTS_RETURNED_TO_ONE_MODEL {
                    Some((repair.model, repair.returned_results + 1))
                } else {
                    publish_repair_instruction_locked(
                        shared,
                        &mut state,
                        operation_id,
                        Some(reason.clone()),
                        false,
                    )?;
                    None
                }
            };
            if let Some((model, returned)) = used_up {
                advance_repair_after_failure(
                    shared,
                    operation_id,
                    model,
                    &format!(
                        "{} handed back {returned} results in a row that could not be taken, the \
                         last because {reason}",
                        model.label()
                    ),
                )?;
                {
                    // The Git lock held here keeps the worker from publishing
                    // the next instruction before it carries the refusal.
                    let mut state = shared.lock_state()?;
                    find_repair_mut(&mut state.persistent.repairs, operation_id)?.notice =
                        Some(bounded(&reason));
                    shared.persist_locked(&state)?;
                }
                shared.wake("repair moved on to the next model")?;
                format!("the repair moves on to the next model in the same chat: {reason}")
            } else {
                shared.changed.notify_all();
                format!("the repair chat was told why its commit could not be taken: {reason}")
            }
        }
    };
    Ok((proposal_id, Some(operation_id.to_owned()), message))
}

fn bound_repair_chat_worktree(
    shared: &Shared,
    binding: &RepairChatBinding,
    chat_id: &str,
    expected: &str,
) -> Result<PathBuf> {
    if binding.chat_id != chat_id {
        bail!("a different Mutator chat is carrying this repair");
    }
    let worktree = canonical_existing(&binding.worktree)?;
    if worktree != binding.worktree {
        bail!("the repair chat's worktree now resolves to a different path");
    }
    let tree = open_chat_worktree(&shared.paths.git_common_directory, &worktree)?;
    if let Some(operation) = agent_git_operation(&tree)? {
        bail!("the repair chat is still in the middle of a Git {operation}");
    }
    require_agent_worktree_clean(&tree, "repair chat worktree")?;
    let head = agent_head(&tree)?;
    if head != expected {
        bail!("the repair chat worktree is at {head}, not handed-back commit {expected}");
    }
    Ok(worktree)
}

fn take_repair_chat_result_locked(
    shared: &Shared,
    operation_id: &str,
    chat_id: &str,
    repaired_oid: &str,
    expected_repositories: &[RepositoryCommit],
) -> Result<RepairChatResult> {
    let repair = {
        let state = shared.lock_state()?;
        if !matches!(
            &state.persistent.phase,
            ManagerPhase::RepairingInChat { operation_id: current, .. } if current == operation_id
        ) {
            bail!("the merge manager is not waiting for this repair's chat");
        }
        let repair = find_repair(&state.persistent.repairs, operation_id)?.clone();
        if repair.status != RepairStatus::AwaitingEdits {
            bail!("the repair is no longer awaiting a result");
        }
        repair
    };
    let binding = repair
        .repair_chat
        .clone()
        .ok_or_else(|| anyhow!("no Mutator chat is carrying this repair"))?;
    bound_repair_chat_worktree(shared, &binding, chat_id, repaired_oid)?;
    let repository = &shared.paths.repository_root;
    let base = &repair.before_oid;
    if !is_ancestor(repository, base, repaired_oid)? {
        return Ok(RepairChatResult::Returned(format!(
            "commit {repaired_oid} does not descend from the repair's base {base}; build the repair on top of {base} instead of replacing it"
        )));
    }
    if let Some(incoming) = repair_incoming_oid(&repair) {
        if !is_ancestor(repository, incoming, repaired_oid)? {
            return Ok(RepairChatResult::Returned(format!(
                "commit {repaired_oid} does not contain {incoming}; merge it into this chat's branch and resolve the conflicts"
            )));
        }
    }
    // Work in a repository the chat never got into the repair would be lost
    // if the rest were taken.
    if let Some(reason) = unregistered_repair_work(shared, &repair, expected_repositories)? {
        return Ok(RepairChatResult::Returned(reason));
    }
    let repositories =
        match repair_chat_repositories(shared, &repair, &binding, expected_repositories)? {
            Ok(repositories) => repositories,
            Err(reason) => return Ok(RepairChatResult::Returned(reason)),
        };
    let repositories_changed = repositories
        .results
        .iter()
        .any(|part| part.resulting_oid != part.before_oid);
    if repaired_oid == base && !repositories_changed {
        if repair.operation == GitOperationKind::DeclinedDependencyLanding {
            return Ok(RepairChatResult::Returned(
                UNCHANGED_DECLINE_HAND_BACK_MESSAGE.to_owned(),
            ));
        }
        if repair.operation == GitOperationKind::ValidationFailure {
            // The chat found nothing to change. The failed gate may run once
            // more on the exact same commit; a second failure moves on to the
            // next model.
            return_clean_validation_repair_to_pipeline(shared, operation_id, base)?;
            return Ok(RepairChatResult::Taken(
                "the repair chat changed nothing; the exact commit is built and tested once more"
                    .to_owned(),
            ));
        }
        return Ok(RepairChatResult::Returned(
            "the chat's branch is still exactly the repair's base".to_owned(),
        ));
    }
    let range = match classify_chat_range(repository, base, repaired_oid, "repair chat result")? {
        Eligibility::Eligible(range) => range,
        Eligibility::Ineligible(reason) => return Ok(RepairChatResult::Returned(reason)),
    };
    // A repair's repository paths are among its changed paths, so a change to
    // a repository app's license exceptions or a repository's own settings
    // stops for a person exactly as the license policy does.
    let mut changed_paths = range.changed_paths.clone();
    changed_paths.extend(repositories.changed_paths.iter().cloned());
    let mut decision_paths =
        repair_paths_requiring_a_decision(repository, base, repaired_oid, &changed_paths)?;
    decision_paths
        .acceptance_paths
        .extend(repair_repository_test_selection_paths(
            shared,
            &repositories.results,
            &changed_paths,
        )?);
    decision_paths.acceptance_paths.sort();
    decision_paths.acceptance_paths.dedup();
    // Because this repair joins an auto-landing integration without prior approval, an enabled
    // root-code stop forces any root-code or unclassifiable change to await human approval
    // regardless of model or batch.
    let root_code = root_code_held_by_the_stop(shared, base, repaired_oid, &range.changed_paths);
    record_repair_repository_results(shared, operation_id, repositories.results.clone())?;
    let repair = RepairRecord {
        repositories: repositories.results,
        ..repair
    };
    if let Some(root) = root_code {
        decision_paths
            .broker_paths
            .extend(root_code_hold_paths(&root, &range.changed_paths));
        normalize_repair_decision_path_classes(
            &mut decision_paths.broker_paths,
            &mut decision_paths.acceptance_paths,
        );
        hold_unexpected_repair(
            shared,
            &repair,
            repaired_oid,
            &changed_paths,
            decision_paths,
        )?;
        return Ok(RepairChatResult::Taken(format!(
            "the repair chat's commit changed {}; it waits for a person's decision",
            root_code_hold_description(&root)
        )));
    }
    if hold_untrusted_sensitive_repair(
        shared,
        &repair,
        repaired_oid,
        &changed_paths,
        decision_paths,
    )? {
        return Ok(RepairChatResult::Taken(
            "the repair chat's commit changes paths its model may not change unattended; it waits for a person's decision".to_owned(),
        ));
    }
    let classification_base =
        repair_classification_base(&shared.lock_state()?.persistent, &repair)?;
    if let Err(error) = require_range_within_class(
        repository,
        &classification_base,
        repaired_oid,
        "automatic repair result",
        batch_allowance(shared)?,
    ) {
        let refusal = class_refusal(error)?;
        return Ok(RepairChatResult::Returned(format!(
            "commit {repaired_oid} {}",
            refusal.explanation()
        )));
    }
    ensure_proposal_reference(repository, repaired_oid)?;
    reset_scratch_to_locked(shared, repaired_oid)?;
    finalize_repair_for_approval(shared, operation_id, repaired_oid)?;
    automatically_accept_repair_locked(shared, operation_id)?;
    Ok(RepairChatResult::Taken(format!(
        "the repair chat's commit {repaired_oid} is the integration now; authoritative validation will rerun"
    )))
}

/// A person handed back a later commit of the chat whose repair waits for
/// their decision. The press is the decision, so the commit's paths are
/// authorized as the decision's own would have been.
fn accept_decided_repair_chat_locked(
    shared: &Shared,
    operation_id: &str,
    chat_id: &str,
    repaired_oid: &str,
    expected_repositories: &[RepositoryCommit],
) -> Result<ActionResult> {
    let (binding, proposal_id, base_oid, grant_broker_authorization, result_allows_broker) = {
        let state = shared.lock_state()?;
        let repair = find_repair(&state.persistent.repairs, operation_id)?;
        if repair.status != RepairStatus::AwaitingDecision {
            bail!("repair is not awaiting a decision");
        }
        let pending = unexpected_repair_phase(&state.persistent.phase)?;
        if pending.operation_id != operation_id {
            bail!("repair operation changed before the chat's commit could be taken");
        }
        let source_allows_broker = integration_batch_allows_stable(&state.persistent.proposals);
        (
            repair
                .repair_chat
                .clone()
                .ok_or_else(|| anyhow!("no Mutator chat is carrying this repair"))?,
            repair.proposal_id.clone(),
            pending.before_oid,
            pending.paths.allows_broker_changes(),
            pending.paths.result_allows_broker(source_allows_broker),
        )
    };
    bound_repair_chat_worktree(shared, &binding, chat_id, repaired_oid)?;
    if !is_ancestor(&shared.paths.repository_root, &base_oid, repaired_oid)? {
        bail!("repair chat result is not descended from the repair's exact base {base_oid}");
    }
    let repair = find_repair(&shared.lock_state()?.persistent.repairs, operation_id)?.clone();
    if let Some(incoming) = repair_incoming_oid(&repair) {
        if !is_ancestor(&shared.paths.repository_root, incoming, repaired_oid)? {
            bail!(
                "commit {repaired_oid} does not contain {incoming}; merge it into this chat's branch and resolve the conflicts"
            );
        }
    }
    if let Some(reason) = unregistered_repair_work(shared, &repair, expected_repositories)? {
        bail!("{reason}");
    }
    let repositories =
        match repair_chat_repositories(shared, &repair, &binding, expected_repositories)? {
            Ok(repositories) => repositories,
            Err(reason) => bail!("{reason}"),
        };
    record_repair_repository_results(shared, operation_id, repositories.results)?;
    let classification_base =
        repair_classification_base(&shared.lock_state()?.persistent, &repair)?;
    require_range_within_class(
        &shared.paths.repository_root,
        &classification_base,
        repaired_oid,
        "Mutator repair result",
        batch_allowance_with(shared, result_allows_broker)?,
    )?;
    ensure_proposal_reference(&shared.paths.repository_root, repaired_oid)?;
    persist_repair_decision_approval(
        shared,
        operation_id,
        repaired_oid,
        grant_broker_authorization,
    )?;
    reset_scratch_to_locked(shared, repaired_oid)?;
    complete_approved_repair_locked_with_class(
        shared,
        operation_id,
        repaired_oid,
        result_allows_broker,
    )?;
    shared.wake("Mutator repair accepted")?;
    Ok((
        proposal_id,
        Some(operation_id.to_owned()),
        "exact Mutator repair accepted; authoritative validation will rerun".to_owned(),
    ))
}

pub(super) fn pending_validation_repair_source_is_current(
    shared: &Shared,
    operation_id: &str,
) -> Result<bool> {
    let (pending_oid, recorded_branch, requires_check) = {
        let state = shared.lock_state()?;
        let repair = find_repair(&state.persistent.repairs, operation_id)?;
        let pending_oid = state.persistent.integration.pending_publication_oid.clone();
        let requires_check = repair.operation == GitOperationKind::ValidationFailure
            && pending_oid.as_deref() == Some(repair.before_oid.as_str());
        (
            pending_oid.unwrap_or_else(|| repair.before_oid.clone()),
            state.persistent.canonical.branch.clone(),
            requires_check,
        )
    };
    if !requires_check {
        return Ok(true);
    }

    let purpose = CrossProcessLockPurpose::CanonicalValidationRepairCheck;
    let canonical_guard = match try_lock_canonical_operation(shared, purpose) {
        Ok(guard) => guard,
        Err(error) => {
            shared.record_event(ManagerEventKind::Waiting {
                reason: bounded(&format!(
                    "pending validation repair cannot recheck the canonical-operation lock: {error:#}; no repair instruction was published"
                )),
            })?;
            return Ok(false);
        }
    };
    let Some(_canonical_guard) = canonical_guard else {
        shared.record_event(ManagerEventKind::Waiting {
            reason: bounded(&format!(
                "pending validation repair is waiting to recheck canonical source; no repair instruction was published; {}",
                canonical_operation_contention_detail(shared, purpose)
            )),
        })?;
        return Ok(false);
    };
    let observation = match inspect_canonical(&shared.paths.repository_root) {
        Ok(observation) => observation,
        Err(error) if canonical_observation_is_contradictory(&error) => {
            shared.block(
                format!(
                    "pending validation repair could not prove its canonical branch: {error:#}"
                ),
                "restore the canonical checkout to its recorded branch before explicitly resuming",
            )?;
            return Ok(false);
        }
        Err(error) => {
            shared.record_event(ManagerEventKind::Waiting {
                reason: bounded(&format!(
                    "pending validation repair could not recheck canonical source: {error:#}; no repair instruction was published"
                )),
            })?;
            return Ok(false);
        }
    };
    if recorded_branch.as_deref() != Some(observation.branch.as_str()) {
        shared.block(
            format!(
                "canonical branch changed to {} while pending validation repair {operation_id} still targets {pending_oid}",
                observation.branch
            ),
            "inspect the canonical branch and pending publication before explicitly resuming",
        )?;
        return Ok(false);
    }
    if !observation.clean {
        // Do not overwrite the repair phase with a cleanliness wait, or retry loses the repair
        // owner and duplicates or blocks.
        shared.record_event(ManagerEventKind::Waiting {
            reason: format!(
                "pending validation repair publishes no instruction while canonical source is dirty: {}",
                observation
                    .dirty_detail
                    .as_deref()
                    .unwrap_or("cleanliness check found an unspecified input")
            ),
        })?;
        return Ok(false);
    }
    if observation.oid != pending_oid {
        let base_oid = shared
            .lock_state()?
            .persistent
            .canonical
            .integration_base_oid
            .clone();
        let safely_superseded = if base_oid.as_deref() == Some(observation.oid.as_str()) {
            true
        } else {
            match is_ancestor(
                &shared.paths.repository_root,
                &pending_oid,
                &observation.oid,
            ) {
                Ok(advanced) => advanced,
                Err(error) => {
                    shared.record_event(ManagerEventKind::Waiting {
                        reason: bounded(&format!(
                            "pending validation repair source ancestry could not be rechecked: {error:#}; no repair instruction was published"
                        )),
                    })?;
                    return Ok(false);
                }
            }
        };
        if !safely_superseded {
            shared.block(
                format!(
                    "canonical source moved from pending repair {pending_oid} to unrelated commit {}",
                    observation.oid
                ),
                "inspect the rewritten canonical history and pending repair before explicitly resuming",
            )?;
            return Ok(false);
        }
        // Supersede stale repair before releasing canonical lock so a crash/restart cannot
        // resurrect it unchecked.
        let superseded = supersede_pending_validation_repair(
            shared,
            &pending_oid,
            Some(operation_id),
            ValidationRepairSupersession::PreserveOutcome,
        )?;
        if superseded.as_deref() != Some(operation_id) {
            bail!(
                "pending validation repair {operation_id} no longer matches exact integration {pending_oid} while retiring its stale source authorization"
            );
        }
        shared.record_event(ManagerEventKind::Waiting {
            reason: format!(
                "canonical source moved from pending repair commit {pending_oid} to {}; pending publication recovery will classify it before any repair instruction",
                observation.oid
            ),
        })?;
        return Ok(false);
    }
    Ok(true)
}

pub(super) fn automatically_accept_repair(shared: &Shared, operation_id: &str) -> Result<()> {
    let _git_guard = shared
        .git_operation
        .lock()
        .map_err(|_| anyhow!("merge-manager Git lock was poisoned"))?;
    automatically_accept_repair_locked(shared, operation_id)
}

pub(super) fn automatically_accept_repair_locked(
    shared: &Shared,
    operation_id: &str,
) -> Result<()> {
    let repaired_oid = {
        let state = shared.lock_state()?;
        find_repair(&state.persistent.repairs, operation_id)?
            .resulting_oid
            .clone()
    };
    let repaired_oid = repaired_oid
        .ok_or_else(|| anyhow!("repair awaiting adoption has no exact resulting commit"))?;
    approve_repair_locked(shared, operation_id, &repaired_oid)?;
    shared.record_event(ManagerEventKind::Diagnostic {
        message: format!(
            "automatic repair {operation_id} advanced integration to {repaired_oid}; authoritative validation will rerun"
        ),
    })?;
    Ok(())
}

/// Stops sensitive repairs unless made by a Flagship (top-row) model, except third-party license
/// policy changes which always stop. Trusted broker edits still record durable operation-scoped
/// authority so crash recovery and later checks retain why the stable path is allowed.
pub(super) fn hold_untrusted_sensitive_repair(
    shared: &Shared,
    repair: &RepairRecord,
    repaired_oid: &str,
    changed_paths: &[String],
    decision_paths: RepairDecisionPaths,
) -> Result<bool> {
    let source_allows_broker = source_batch_allows_stable(shared)?;
    if !decision_paths.requires_explicit_decision(source_allows_broker) {
        return Ok(false);
    }
    let operation_id = repair.operation_id.as_str();
    let needs_a_person = decision_paths.needs_a_person_whatever_the_model();
    if needs_a_person || !repair.model.is_flagship() {
        hold_unexpected_repair(shared, repair, repaired_oid, changed_paths, decision_paths)?;
        return Ok(true);
    }
    if decision_paths.allows_broker_changes() && !source_allows_broker {
        let mut state = shared.lock_state()?;
        let durable = find_repair(&state.persistent.repairs, operation_id)?;
        if durable.status != RepairStatus::AwaitingEdits || durable.model != repair.model {
            bail!("sensitive repair changed before its trusted model could be recorded");
        }
        state.persistent.stable_repair_authorization = Some(operation_id.to_owned());
        shared.persist_locked(&state)?;
    }
    shared.record_event(ManagerEventKind::Diagnostic {
        message: format!(
            "trusted {} repair {operation_id} changed {}; continuing without a human decision",
            repair.model.label(),
            repair_decision_label(&decision_paths)
        ),
    })?;
    Ok(false)
}

/// The exact patch a person is shown about one repair chat result: what the
/// chat's own changed paths hold at `repaired_oid` against the repair's base.
pub(super) fn repair_chat_patch(
    repository: &Path,
    base_oid: &str,
    repaired_oid: &str,
    paths: &[String],
) -> Result<Vec<u8>> {
    let mut arguments = vec![
        OsString::from("--literal-pathspecs"),
        OsString::from("diff"),
        OsString::from("--binary"),
        OsString::from("--full-index"),
        OsString::from("--no-ext-diff"),
        OsString::from("--no-textconv"),
        OsString::from(base_oid),
        OsString::from(repaired_oid),
        OsString::from("--"),
    ];
    arguments.extend(paths.iter().map(OsString::from));
    let patch = run_git_raw(repository, arguments, MAX_REPAIR_PATCH_BYTES as usize)?;
    if !patch.status.success() {
        bail!(
            "capture the repair chat's patch: {}",
            bounded_output(if patch.stderr.is_empty() {
                &patch.stdout
            } else {
                &patch.stderr
            })
        );
    }
    if patch.stdout.is_empty() {
        bail!("the repair chat's patch is empty");
    }
    Ok(patch.stdout)
}

/// The patch a person decides on: SeedDesk's part from [`repair_chat_patch`]
/// over its own changed paths, then each asset repository's handed-back part
/// with its paths below `app-repositories/<name>/`.
pub(super) fn full_repair_patch(
    shared: &Shared,
    repair: &RepairRecord,
    repaired_oid: &str,
    changed_paths: &[String],
) -> Result<Vec<u8>> {
    let seeddesk_paths = changed_paths
        .iter()
        .filter(|path| !path.starts_with("app-repositories/"))
        .cloned()
        .collect::<Vec<_>>();
    let mut patch = if seeddesk_paths.is_empty() {
        Vec::new()
    } else {
        repair_chat_patch(
            &shared.paths.repository_root,
            &repair.before_oid,
            repaired_oid,
            &seeddesk_paths,
        )?
    };
    patch.extend(repair_repositories_patch(shared, &repair.repositories)?);
    if patch.is_empty() {
        bail!("the repair chat's patch is empty");
    }
    Ok(patch)
}

pub(super) fn hold_unexpected_repair(
    shared: &Shared,
    repair: &RepairRecord,
    repaired_oid: &str,
    changed_paths: &[String],
    decision_paths: RepairDecisionPaths,
) -> Result<()> {
    let operation_id = repair.operation_id.as_str();
    let patch = full_repair_patch(shared, repair, repaired_oid, changed_paths)?;
    let diff_sha256 = seeddesk_core::digest::hex(Sha256::digest(&patch));
    let patch_path = shared.paths.validation_directory.join(format!(
        "unexpected-repair-{operation_id}-{}.patch",
        &diff_sha256[..16]
    ));
    publish_private_artifact(&patch_path, &patch, "unexpected repair patch")?;
    ensure_proposal_reference(&shared.paths.repository_root, repaired_oid)?;
    {
        let mut state = shared.lock_state()?;
        let validation_output_path = state
            .persistent
            .integration
            .validation
            .as_ref()
            .map(|validation| validation.output_path.clone());
        let durable = find_repair_mut(&mut state.persistent.repairs, operation_id)?;
        if durable.status != RepairStatus::AwaitingEdits {
            bail!("unexpected repair changed before it could stop");
        }
        durable.status = RepairStatus::AwaitingDecision;
        let phase = ManagerPhase::AwaitingUnexpectedRepairDecision {
            operation_id: operation_id.to_owned(),
            before_oid: repair.before_oid.clone(),
            repaired_oid: repaired_oid.to_owned(),
            diff_sha256: diff_sha256.clone(),
            broker_paths: decision_paths.broker_paths.clone(),
            acceptance_paths: decision_paths.acceptance_paths.clone(),
            patch_path: patch_path.clone(),
            validation_output_path,
        };
        let _ = shared.set_phase_locked(&mut state, phase)?;
        shared.record_event_locked(
            &mut state,
            ManagerEventKind::UnexpectedRepairDecision {
                operation_id: operation_id.to_owned(),
                diff_sha256,
                broker_paths: decision_paths.broker_paths,
                acceptance_paths: decision_paths.acceptance_paths,
                patch_path,
            },
        )?;
    }
    shared.changed.notify_all();
    Ok(())
}

/// Publish one private evidence file without ever exposing partially written
/// bytes at its durable name. If that name already exists, replace it only
/// after proving that it is a private regular file owned by this user.
pub(super) fn publish_private_artifact(path: &Path, contents: &[u8], label: &str) -> Result<()> {
    let temporary = path.with_extension(format!("tmp-{}", Uuid::new_v4().simple()));
    let result = (|| {
        #[allow(clippy::disallowed_methods)]
        // host-open: O_CREAT | O_EXCL makes a new file and never opens one put there, so it cannot wait
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&temporary)
            .with_context(|| format!("create temporary {label} {}", temporary.display()))?;
        file.write_all(contents)
            .with_context(|| format!("write temporary {label} {}", temporary.display()))?;
        file.sync_all()
            .with_context(|| format!("sync temporary {label} {}", temporary.display()))?;
        drop(file);

        match fs::hard_link(&temporary, path) {
            Ok(()) => {
                fs::remove_file(&temporary).with_context(|| {
                    format!("remove published {label} temporary {}", temporary.display())
                })?;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                #[allow(clippy::disallowed_methods)]
                // host-open: the manager's own validation folder, which every sandbox hides
                let existing = OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                    .open(path)
                    .with_context(|| format!("reopen interrupted {label} {}", path.display()))?;
                let metadata = existing
                    .metadata()
                    .with_context(|| format!("inspect interrupted {label} {}", path.display()))?;
                let effective_uid = unsafe { libc::geteuid() };
                if !metadata.is_file()
                    || metadata.uid() != effective_uid
                    || metadata.mode() & 0o077 != 0
                {
                    bail!(
                        "existing {label} {} is not a private regular file owned by the merge manager user",
                        path.display()
                    );
                }
                let mut existing_bytes = Vec::with_capacity(contents.len().min(4096));
                existing
                    .take(contents.len().saturating_add(1) as u64)
                    .read_to_end(&mut existing_bytes)
                    .with_context(|| format!("read interrupted {label} {}", path.display()))?;
                if existing_bytes == contents {
                    fs::remove_file(&temporary).with_context(|| {
                        format!("remove redundant {label} temporary {}", temporary.display())
                    })?;
                } else {
                    // Atomic rename over an existing partial file at the hash-derived path is safe
                    // and preserves crash atomicity.
                    fs::rename(&temporary, path).with_context(|| {
                        format!("replace incomplete {label} {}", path.display())
                    })?;
                }
            }
            Err(error) => {
                return Err(error).with_context(|| format!("publish {label} {}", path.display()));
            }
        }
        sync_parent(path).with_context(|| format!("sync published {label} {}", path.display()))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

pub(super) fn finalize_repair_for_approval(
    shared: &Shared,
    operation_id: &str,
    repaired_oid: &str,
) -> Result<()> {
    require_worktree_clean(
        &shared.paths.scratch_worktree,
        "automatically repaired integration worktree",
    )?;
    let phase_changed = {
        let mut state = shared.lock_state()?;
        let repair = find_repair_mut(&mut state.persistent.repairs, operation_id)?;
        if !matches!(repair.status, RepairStatus::AwaitingEdits) {
            bail!("repair operation changed while its result was being finalized");
        }
        if repair.operation == GitOperationKind::MergeCanonical {
            if let Err(error) = seeddesk_workflow::merge_history::resolved(
                &shared.paths.shared_state_directory,
                &repair.before_oid,
                &repair.target_oid,
                repaired_oid,
            ) {
                eprintln!(
                    "merge-manager could not record canonical conflict resolution: {error:#}"
                );
            }
        }
        repair.resulting_oid = Some(repaired_oid.to_owned());
        repair.status = RepairStatus::AwaitingApproval;
        let proposal_id = repair.proposal_id.clone();
        if let Some(proposal_id) = &proposal_id {
            find_proposal_mut(&mut state.persistent.proposals, proposal_id)?.status =
                ProposalStatus::AwaitingRepairApproval {
                    operation_id: operation_id.to_owned(),
                    repaired_oid: repaired_oid.to_owned(),
                };
        }
        let phase_changed = shared.set_phase_locked(
            &mut state,
            ManagerPhase::AwaitingRepairApproval {
                operation_id: operation_id.to_owned(),
                repaired_oid: repaired_oid.to_owned(),
            },
        )?;
        shared.record_event_locked(
            &mut state,
            ManagerEventKind::GitOperationFinished {
                operation_id: operation_id.to_owned(),
                resulting_oid: repaired_oid.to_owned(),
            },
        )?;
        if let Some(proposal_id) = proposal_id {
            shared.record_event_locked(
                &mut state,
                ManagerEventKind::ProposalStatusChanged {
                    proposal_id,
                    status: ProposalStatus::AwaitingRepairApproval {
                        operation_id: operation_id.to_owned(),
                        repaired_oid: repaired_oid.to_owned(),
                    },
                },
            )?;
        }
        phase_changed
    };
    let _ = phase_changed;
    shared.changed.notify_all();
    Ok(())
}

#[cfg(test)]
mod provider_choice_tests {
    use super::*;

    #[test]
    fn automatic_repairs_read_exactly_the_enabled_providers() {
        use seeddesk_workflow::merge_manager_protocol::enabled_repair_providers;
        let directory = tempfile::tempdir().unwrap();
        let path = directory
            .path()
            .join(seeddesk_core::vm_slots::MUTATOR_SETTINGS_FILE_NAME);
        assert!(enabled_repair_providers(directory.path())
            .unwrap()
            .is_empty());
        seeddesk_atomic_file::write(&path, r#"{"schema":1,"enabled_providers":["claude"]}"#)
            .unwrap();
        assert_eq!(
            enabled_repair_providers(directory.path()).unwrap(),
            vec![RepairBackend::Claude]
        );
        seeddesk_atomic_file::write(
            &path,
            r#"{"schema":1,"enabled_providers":["claude","cursor"]}"#,
        )
        .unwrap();
        assert_eq!(
            enabled_repair_providers(directory.path()).unwrap(),
            vec![RepairBackend::Claude]
        );
        seeddesk_atomic_file::write(&path, r#"{"schema":1}"#).unwrap();
        assert!(enabled_repair_providers(directory.path())
            .unwrap()
            .is_empty());
        seeddesk_atomic_file::write(&path, b"invalid").unwrap();
        assert!(enabled_repair_providers(directory.path()).is_err());
    }
}
