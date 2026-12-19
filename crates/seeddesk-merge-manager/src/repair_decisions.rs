use super::*;

/// Classify the whole repaired integration against the canonical commit it
/// contains. A canonical synchronization brings its target's changes with it;
/// those changes were already authorized where canonical adopted them.
pub(super) fn repair_classification_base(
    state: &PersistentState,
    repair: &RepairRecord,
) -> Result<String> {
    if matches!(
        repair.operation,
        GitOperationKind::RebaseCanonical | GitOperationKind::MergeCanonical
    ) {
        Ok(repair.target_oid.clone())
    } else {
        state
            .canonical
            .integration_base_oid
            .clone()
            .ok_or_else(|| anyhow!("integration base is missing during repair classification"))
    }
}

pub(super) fn approve_repair(
    shared: &Shared,
    operation_id: &str,
    expected_repaired_oid: &str,
) -> Result<ActionResult> {
    let _git_guard = shared
        .git_operation
        .lock()
        .map_err(|_| anyhow!("merge-manager Git lock was poisoned"))?;
    approve_repair_locked(shared, operation_id, expected_repaired_oid)
}

pub(super) fn approve_repair_locked(
    shared: &Shared,
    operation_id: &str,
    expected_repaired_oid: &str,
) -> Result<ActionResult> {
    let expected_repaired_oid =
        normalize_commit_oid(&shared.paths.repository_root, expected_repaired_oid)?;
    let repair = {
        let state = shared.lock_state()?;
        let repair = find_repair(&state.persistent.repairs, operation_id)?.clone();
        if !matches!(
            repair.status,
            RepairStatus::AwaitingApproval | RepairStatus::Approved
        ) || repair.resulting_oid.as_deref() != Some(expected_repaired_oid.as_str())
        {
            bail!("repair record does not match the exact approved commit");
        }
        if repair.status == RepairStatus::Approved
            && !approval_repair_phase_matches(&state.persistent.phase, &repair)
        {
            return Ok((
                repair.proposal_id,
                Some(operation_id.to_owned()),
                "exact repaired commit was already approved".to_owned(),
            ));
        }
        if !approval_repair_phase_matches(&state.persistent.phase, &repair) {
            bail!("repair operation is not awaiting approval");
        }
        repair
    };
    validate_repair_adoption(shared, &repair, &expected_repaired_oid)?;
    if repair.status == RepairStatus::AwaitingApproval {
        let phase_changed = {
            let mut state = shared.lock_state()?;
            let repair = find_repair_mut(&mut state.persistent.repairs, operation_id)?;
            if repair.status != RepairStatus::AwaitingApproval {
                bail!("repair record does not match the exact approved commit");
            }
            repair.status = RepairStatus::Approved;
            shared.set_phase_locked(
                &mut state,
                ManagerPhase::AwaitingRepairApproval {
                    operation_id: operation_id.to_owned(),
                    repaired_oid: expected_repaired_oid.clone(),
                },
            )?
        };
        if phase_changed {
            shared.changed.notify_all();
        }
    }
    complete_approved_repair_locked(shared, operation_id, &expected_repaired_oid)?;
    let proposal_id = repair.proposal_id;
    shared.wake("repair approved")?;
    Ok((
        proposal_id,
        Some(operation_id.to_owned()),
        "exact repaired commit approved".to_owned(),
    ))
}

#[derive(Clone, Debug)]
pub(super) struct PendingRepairDecision {
    pub(super) operation_id: String,
    pub(super) before_oid: String,
    pub(super) repaired_oid: String,
    pub(super) diff_sha256: String,
    pub(super) paths: RepairDecisionPaths,
}

pub(super) fn unexpected_repair_phase(phase: &ManagerPhase) -> Result<PendingRepairDecision> {
    match phase {
        ManagerPhase::AwaitingUnexpectedRepairDecision {
            operation_id,
            before_oid,
            repaired_oid,
            diff_sha256,
            broker_paths,
            acceptance_paths,
            ..
        } => Ok(PendingRepairDecision {
            operation_id: operation_id.clone(),
            before_oid: before_oid.clone(),
            repaired_oid: repaired_oid.clone(),
            diff_sha256: diff_sha256.clone(),
            paths: RepairDecisionPaths {
                source_refusal: None,
                broker_paths: broker_paths.clone(),
                acceptance_paths: acceptance_paths.clone(),
            },
        }),
        _ => bail!("merge manager is not awaiting an unexpected repair decision"),
    }
}

/// Adopts a held repair commit only if its diff SHA-256 still matches what the user saw,
/// re-classifying paths so approval authorizes nothing that changed since.
pub(super) fn accept_unexpected_repair(
    shared: &Shared,
    operation_id: &str,
    expected_diff_sha256: &str,
) -> Result<ActionResult> {
    validate_content_id(expected_diff_sha256)?;
    let _git_guard = shared
        .git_operation
        .lock()
        .map_err(|_| anyhow!("merge-manager Git lock was poisoned"))?;
    let (pending, source_allows_broker) = {
        let state = shared.lock_state()?;
        let repair = find_repair(&state.persistent.repairs, operation_id)?;
        if repair.status == RepairStatus::Approved
            && state.persistent.integration.oid.as_deref() == repair.resulting_oid.as_deref()
        {
            return Ok((
                repair.proposal_id.clone(),
                Some(operation_id.to_owned()),
                "exact unexpected repair was already accepted".to_owned(),
            ));
        }
        if repair.status != RepairStatus::AwaitingDecision {
            bail!("repair is not awaiting an unexpected-change decision");
        }
        (
            unexpected_repair_phase(&state.persistent.phase)?,
            integration_batch_allows_stable(&state.persistent.proposals),
        )
    };
    if pending.operation_id != operation_id || pending.diff_sha256 != expected_diff_sha256 {
        bail!("unexpected repair no longer matches the requested operation and diff");
    }
    let repository = &shared.paths.repository_root;
    let range = match classify_chat_range(
        repository,
        &pending.before_oid,
        &pending.repaired_oid,
        "explicitly accepted repair chat result",
    )? {
        Eligibility::Eligible(range) => range,
        Eligibility::Ineligible(reason) => bail!("{reason}"),
    };
    let repair = find_repair(&shared.lock_state()?.persistent.repairs, operation_id)?.clone();
    let mut changed_paths = range.changed_paths.clone();
    changed_paths.extend(repair_repository_changed_paths(
        shared,
        &repair.repositories,
    )?);
    let patch = full_repair_patch(shared, &repair, &pending.repaired_oid, &changed_paths)?;
    if seeddesk_core::digest::hex(Sha256::digest(&patch)) != pending.diff_sha256 {
        bail!("the repair chat's commit no longer yields the patch that was shown");
    }
    let mut current_paths = repair_paths_requiring_a_decision(
        repository,
        &pending.before_oid,
        &pending.repaired_oid,
        &changed_paths,
    )?;
    current_paths
        .acceptance_paths
        .extend(repair_repository_test_selection_paths(
            shared,
            &repair.repositories,
            &changed_paths,
        )?);
    current_paths.acceptance_paths.sort();
    current_paths.acceptance_paths.dedup();
    // Recompute root-code paths for the range because the root-code stop setting may have changed
    // since the card was shown.
    let root_paths = root_code_hold_paths(
        &root_code_changes_for_range(
            repository,
            &pending.before_oid,
            &pending.repaired_oid,
            &range.changed_paths,
        ),
        &range.changed_paths,
    );
    let shown_broker_paths = current_paths
        .broker_paths
        .iter()
        .all(|path| pending.paths.broker_paths.contains(path))
        && pending
            .paths
            .broker_paths
            .iter()
            .all(|path| current_paths.broker_paths.contains(path) || root_paths.contains(path));
    if !shown_broker_paths || current_paths.acceptance_paths != pending.paths.acceptance_paths {
        bail!("unexpected repair path classification changed after its patch was captured");
    }
    let grant_broker_authorization = pending.paths.allows_broker_changes();
    let result_allows_broker = pending.paths.result_allows_broker(source_allows_broker);
    let decision_label = repair_decision_label(&pending.paths);
    let classification_base =
        repair_classification_base(&shared.lock_state()?.persistent, &repair)?;
    require_range_within_class(
        repository,
        &classification_base,
        &pending.repaired_oid,
        "explicitly accepted unexpected repair",
        batch_allowance_with(shared, result_allows_broker)?,
    )?;
    persist_repair_decision_approval(
        shared,
        operation_id,
        &pending.repaired_oid,
        grant_broker_authorization,
    )?;
    reset_scratch_to_locked(shared, &pending.repaired_oid)?;
    complete_approved_repair_locked_with_class(
        shared,
        operation_id,
        &pending.repaired_oid,
        result_allows_broker,
    )?;
    shared.wake("unexpected repair accepted")?;
    Ok((
        find_repair(&shared.lock_state()?.persistent.repairs, operation_id)?
            .proposal_id
            .clone(),
        Some(operation_id.to_owned()),
        format!("exact {decision_label} accepted; authoritative validation will rerun"),
    ))
}

pub(super) fn persist_repair_decision_approval(
    shared: &Shared,
    operation_id: &str,
    repaired_oid: &str,
    grant_broker_authorization: bool,
) -> Result<()> {
    let mut state = shared.lock_state()?;
    let repair = find_repair_mut(&mut state.persistent.repairs, operation_id)?;
    if repair.status != RepairStatus::AwaitingDecision {
        bail!("unexpected repair decision changed before approval was recorded");
    }
    repair.resulting_oid = Some(repaired_oid.to_owned());
    repair.status = RepairStatus::Approved;
    // The press covers the root paths listed by this exact repair result's own
    // range at landing.
    let accepted = PersonAcceptedRepair {
        before_oid: repair.before_oid.clone(),
        resulting_oid: repaired_oid.to_owned(),
    };
    let remembered = &mut state.persistent.person_accepted_repairs;
    remembered.retain(|known| known != &accepted);
    remembered.push(accepted);
    let excess = remembered.len().saturating_sub(MAX_PERSON_ACCEPTED_REPAIRS);
    remembered.drain(..excess);
    if grant_broker_authorization {
        state.persistent.stable_repair_authorization = Some(operation_id.to_owned());
    } else if state.persistent.stable_repair_authorization.as_deref() == Some(operation_id) {
        state.persistent.stable_repair_authorization = None;
    }
    shared.record_event_locked(
        &mut state,
        ManagerEventKind::GitOperationFinished {
            operation_id: operation_id.to_owned(),
            resulting_oid: repaired_oid.to_owned(),
        },
    )?;
    Ok(())
}

pub(super) fn approval_repair_phase_matches(phase: &ManagerPhase, repair: &RepairRecord) -> bool {
    matches!(
        phase,
        ManagerPhase::AwaitingRepairApproval {
            operation_id,
            repaired_oid,
        } if operation_id == &repair.operation_id
            && Some(repaired_oid.as_str()) == repair.resulting_oid.as_deref()
    )
}

pub(super) fn validate_repair_adoption(
    shared: &Shared,
    repair: &RepairRecord,
    expected_oid: &str,
) -> Result<()> {
    validate_repair_adoption_with_class(shared, repair, expected_oid, batch_allows_stable(shared)?)
}

pub(super) fn validate_repair_adoption_with_class(
    shared: &Shared,
    repair: &RepairRecord,
    expected_oid: &str,
    allow_stable: bool,
) -> Result<()> {
    require_manager_scratch_identity(shared)?;
    let scratch_head = git_stdout(&shared.paths.scratch_worktree, ["rev-parse", "HEAD"])?;
    if scratch_head != expected_oid {
        bail!("scratch worktree is at {scratch_head}, not exact repair {expected_oid}");
    }
    require_worktree_clean(&shared.paths.scratch_worktree, "repair adoption worktree")?;
    if let Some(operation) = canonical_git_operation(&shared.paths.scratch_worktree)? {
        bail!("repair adoption still has an in-progress Git transaction ({operation})");
    }
    let canonical_operation = matches!(
        repair.operation,
        GitOperationKind::RebaseCanonical | GitOperationKind::MergeCanonical
    );
    let ancestry_base = if canonical_operation {
        &repair.target_oid
    } else {
        &repair.before_oid
    };
    if !is_ancestor(&shared.paths.repository_root, ancestry_base, expected_oid)? {
        bail!("repair result {expected_oid} is not descended from required base {ancestry_base}");
    }
    if matches!(
        repair.operation,
        GitOperationKind::MergeCanonical | GitOperationKind::MergeProposal
    ) {
        if !is_ancestor(
            &shared.paths.repository_root,
            &repair.before_oid,
            expected_oid,
        )? {
            bail!(
                "merge repair result {expected_oid} does not contain prior integration {}",
                repair.before_oid
            );
        }
        if !is_ancestor(
            &shared.paths.repository_root,
            &repair.target_oid,
            expected_oid,
        )? {
            bail!(
                "merge repair result {expected_oid} does not contain merged target {}",
                repair.target_oid
            );
        }
    }
    let classification_base = repair_classification_base(&shared.lock_state()?.persistent, repair)?;
    require_range_within_class(
        &shared.paths.repository_root,
        &classification_base,
        expected_oid,
        "approved repair result",
        batch_allowance_with(shared, allow_stable)?,
    )?;
    Ok(())
}

pub(super) fn complete_approved_repair(
    shared: &Shared,
    operation_id: &str,
    expected_repaired_oid: &str,
) -> Result<()> {
    let _git_guard = shared
        .git_operation
        .lock()
        .map_err(|_| anyhow!("merge-manager Git lock was poisoned"))?;
    complete_approved_repair_locked(shared, operation_id, expected_repaired_oid)
}

pub(super) fn complete_approved_repair_locked(
    shared: &Shared,
    operation_id: &str,
    expected_repaired_oid: &str,
) -> Result<()> {
    complete_approved_repair_locked_with_class(
        shared,
        operation_id,
        expected_repaired_oid,
        batch_allows_stable(shared)?,
    )
}

pub(super) fn complete_approved_repair_locked_with_class(
    shared: &Shared,
    operation_id: &str,
    expected_repaired_oid: &str,
    allow_stable: bool,
) -> Result<()> {
    let repair = {
        let state = shared.lock_state()?;
        let repair = find_repair(&state.persistent.repairs, operation_id)?.clone();
        if repair.status != RepairStatus::Approved
            || repair.resulting_oid.as_deref() != Some(expected_repaired_oid)
        {
            bail!("approved repair intent no longer matches its exact commit");
        }
        repair
    };
    // Recheck every mutable precondition immediately before advancing the ref.
    validate_repair_adoption_with_class(shared, &repair, expected_repaired_oid, allow_stable)?;
    adopt_repair_repository_results(shared, &repair)?;
    update_integration_reference(shared, expected_repaired_oid)?;
    let proposal_status = ProposalStatus::Integrated {
        integration_oid: expected_repaired_oid.to_owned(),
    };
    let (proposal_changed, phase_changed) = {
        let mut state = shared.lock_state()?;
        let durable = find_repair(&state.persistent.repairs, operation_id)?;
        if durable.status != RepairStatus::Approved
            || durable.resulting_oid.as_deref() != Some(expected_repaired_oid)
        {
            bail!("approved repair intent changed before state completion");
        }
        state.persistent.integration.oid = Some(expected_repaired_oid.to_owned());
        invalidate_integration_validation(&mut state.persistent);
        let _ = clear_dependency_approval_locked(shared, &mut state)?;
        let mut changed_proposals = Vec::new();
        if matches!(
            repair.operation,
            GitOperationKind::RebaseCanonical | GitOperationKind::MergeCanonical
        ) {
            state.persistent.canonical.integration_base_oid = Some(repair.target_oid.clone());
            let canonical_status = if repair.operation == GitOperationKind::RebaseCanonical
                && expected_repaired_oid == repair.target_oid
            {
                // Collapsed rebase matched target_oid with no remaining batch; mark Withdrawn so
                // proposals aren't stranded as Integrated.
                ProposalStatus::Withdrawn
            } else {
                proposal_status.clone()
            };
            for proposal in &mut state.persistent.proposals {
                if matches!(proposal.status, ProposalStatus::Integrated { .. }) {
                    proposal.status = canonical_status.clone();
                    changed_proposals
                        .push((proposal.proposal_id.clone(), canonical_status.clone()));
                }
            }
        }
        if repair.operation == GitOperationKind::ValidationFailure {
            for proposal in &mut state.persistent.proposals {
                if matches!(proposal.status, ProposalStatus::Integrated { .. }) {
                    proposal.status = proposal_status.clone();
                    changed_proposals.push((proposal.proposal_id.clone(), proposal_status.clone()));
                }
            }
        }
        if let Some(proposal_id) = &repair.proposal_id {
            find_proposal_mut(&mut state.persistent.proposals, proposal_id)?.status =
                proposal_status.clone();
            changed_proposals.push((proposal_id.clone(), proposal_status.clone()));
        }
        let phase_changed = shared.set_phase_locked(&mut state, ManagerPhase::Idle)?;
        let proposal_changed = !changed_proposals.is_empty();
        for (proposal_id, status) in changed_proposals {
            shared.record_event_locked(
                &mut state,
                ManagerEventKind::ProposalStatusChanged {
                    proposal_id,
                    status,
                },
            )?;
        }
        (proposal_changed, phase_changed)
    };
    if phase_changed || proposal_changed {
        shared.changed.notify_all();
    }
    Ok(())
}
