use super::*;

pub(super) fn recover_interrupted_git_transaction(shared: &Shared) -> Result<()> {
    // Always verify scratch identity here; direct callers must never reset an unverified checkout.
    if !recover_startup_scratch(shared)? {
        return Ok(());
    }
    recover_interrupted_git_transaction_with_verified_scratch(shared)
}

pub(super) fn recover_interrupted_git_transaction_with_verified_scratch(
    shared: &Shared,
) -> Result<()> {
    let phase = shared.lock_state()?.persistent.phase.clone();
    match phase {
        ManagerPhase::AdoptingCanonical { branch, oid } => {
            recover_canonical_adoption(shared, &branch, &oid)?;
        }
        ManagerPhase::PreparingProposal { proposal_id } => {
            {
                let mut state = shared.lock_state()?;
                let proposal = find_proposal_mut(&mut state.persistent.proposals, &proposal_id)?;
                if proposal.status == ProposalStatus::Integrating {
                    proposal.status = ProposalStatus::Queued;
                }
                let status = proposal.status.clone();
                let _ = shared.set_phase_locked(&mut state, ManagerPhase::Idle)?;
                shared.record_event_locked(
                    &mut state,
                    ManagerEventKind::ProposalStatusChanged {
                        proposal_id,
                        status,
                    },
                )?;
            }
            shared.changed.notify_all();
        }
        ManagerPhase::SyncingCanonical { onto_oid, .. } => {
            let before_oid = shared
                .lock_state()?
                .persistent
                .integration
                .oid
                .clone()
                .ok_or_else(|| {
                    anyhow!("interrupted canonical rebase has no recorded integration OID")
                })?;
            // `SyncingCanonical` predates DAG-native integration. Finish or
            // safely roll back an old daemon's exact rebase transaction.
            recover_interrupted_rebase(
                shared,
                GitOperationKind::RebaseCanonical,
                None,
                &before_oid,
                &onto_oid,
            )?;
        }
        ManagerPhase::MergingCanonical {
            integration_oid,
            canonical_oid,
        } => {
            recover_interrupted_merge(
                shared,
                GitOperationKind::MergeCanonical,
                None,
                &integration_oid,
                &canonical_oid,
            )?;
        }
        ManagerPhase::RebasingProposal {
            proposal_id,
            onto_oid,
        } => {
            let proposal = {
                let state = shared.lock_state()?;
                state
                    .persistent
                    .proposals
                    .iter()
                    .find(|proposal| proposal.proposal_id == proposal_id)
                    .cloned()
                    .ok_or_else(|| {
                        anyhow!(
                            "interrupted proposal replay references unknown proposal {proposal_id}"
                        )
                    })?
            };
            if let Some(reason) = durable_approval_error(&proposal) {
                let _git_guard = shared
                    .git_operation
                    .lock()
                    .map_err(|_| anyhow!("merge-manager Git lock was poisoned"))?;
                abort_operation_if_present(
                    &shared.paths.scratch_worktree,
                    GitOperationKind::RebaseProposal,
                )?;
                reset_scratch_to_locked(shared, &onto_oid)?;
                let status = ProposalStatus::Blocked { reason };
                {
                    let mut state = shared.lock_state()?;
                    let proposal =
                        find_proposal_mut(&mut state.persistent.proposals, &proposal_id)?;
                    proposal.status = status.clone();
                    let _ = shared.set_phase_locked(&mut state, ManagerPhase::Idle)?;
                    shared.record_event_locked(
                        &mut state,
                        ManagerEventKind::ProposalStatusChanged {
                            proposal_id,
                            status,
                        },
                    )?;
                }
                shared.changed.notify_all();
                return Ok(());
            }
            recover_interrupted_rebase(
                shared,
                GitOperationKind::RebaseProposal,
                Some(&proposal_id),
                &onto_oid,
                &proposal.commit_oid,
            )?;
        }
        ManagerPhase::MergingProposal {
            proposal_id,
            into_oid,
        } => {
            let proposal = {
                let state = shared.lock_state()?;
                state
                    .persistent
                    .proposals
                    .iter()
                    .find(|proposal| proposal.proposal_id == proposal_id)
                    .cloned()
                    .ok_or_else(|| {
                        anyhow!(
                            "interrupted proposal merge references unknown proposal {proposal_id}"
                        )
                    })?
            };
            if let Some(reason) = durable_approval_error(&proposal) {
                let _git_guard = shared
                    .git_operation
                    .lock()
                    .map_err(|_| anyhow!("merge-manager Git lock was poisoned"))?;
                abort_operation_if_present(
                    &shared.paths.scratch_worktree,
                    GitOperationKind::MergeProposal,
                )?;
                reset_scratch_to_locked(shared, &into_oid)?;
                let status = ProposalStatus::Blocked { reason };
                {
                    let mut state = shared.lock_state()?;
                    let proposal =
                        find_proposal_mut(&mut state.persistent.proposals, &proposal_id)?;
                    proposal.status = status.clone();
                    let _ = shared.set_phase_locked(&mut state, ManagerPhase::Idle)?;
                    shared.record_event_locked(
                        &mut state,
                        ManagerEventKind::ProposalStatusChanged {
                            proposal_id,
                            status,
                        },
                    )?;
                }
                shared.changed.notify_all();
                return Ok(());
            }
            recover_interrupted_merge(
                shared,
                GitOperationKind::MergeProposal,
                Some(&proposal_id),
                &into_oid,
                &proposal.commit_oid,
            )?;
        }
        ManagerPhase::RepairingInChat { operation_id, .. }
        | ManagerPhase::AwaitingRepairApproval { operation_id, .. }
        | ManagerPhase::AwaitingUnexpectedRepairDecision { operation_id, .. } => {
            let repair = {
                let state = shared.lock_state()?;
                find_repair(&state.persistent.repairs, &operation_id)?.clone()
            };
            match repair.status {
                RepairStatus::Approved => {
                    let resulting_oid = repair.resulting_oid.as_deref().ok_or_else(|| {
                        anyhow!("approved repair {operation_id} has no exact resulting commit")
                    })?;
                    let decision_allows_broker = {
                        let state = shared.lock_state()?;
                        match &state.persistent.phase {
                            ManagerPhase::AwaitingUnexpectedRepairDecision {
                                broker_paths, ..
                            } => Some(
                                !broker_paths.is_empty()
                                    || integration_batch_allows_stable(&state.persistent.proposals),
                            ),
                            _ => None,
                        }
                    };
                    let completed = if let Some(allows_broker_changes) = decision_allows_broker {
                        let _git_guard = shared
                            .git_operation
                            .lock()
                            .map_err(|_| anyhow!("merge-manager Git lock was poisoned"))?;
                        let scratch_head =
                            git_stdout(&shared.paths.scratch_worktree, ["rev-parse", "HEAD"])?;
                        if scratch_head != resulting_oid
                            || !worktree_is_clean(&shared.paths.scratch_worktree)?
                        {
                            reset_scratch_to_locked(shared, resulting_oid)?;
                        }
                        complete_approved_repair_locked_with_class(
                            shared,
                            &operation_id,
                            resulting_oid,
                            allows_broker_changes,
                        )
                    } else {
                        complete_approved_repair(shared, &operation_id, resulting_oid)
                    };
                    stop_refused_repair(shared, &repair, completed)?;
                }
                RepairStatus::Rejected => {}
                // The chat carries the repair; reconciling it brings the
                // scratch checkout back to its base.
                RepairStatus::AwaitingEdits => {}
                RepairStatus::AwaitingApproval => {
                    let accepted = automatically_accept_repair(shared, &operation_id);
                    stop_refused_repair(shared, &repair, accepted)?;
                }
                RepairStatus::AwaitingDecision => {}
                RepairStatus::Superseded => {
                    shared.set_phase(ManagerPhase::Idle)?;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn recover_canonical_adoption(
    shared: &Shared,
    expected_branch: &str,
    expected_oid: &str,
) -> Result<()> {
    let purpose = CrossProcessLockPurpose::CanonicalAdoptionRecovery;
    let _canonical_guard = try_lock_canonical_operation(shared, purpose)?.ok_or_else(|| {
        anyhow!(
            "canonical adoption recovery is waiting for the operation lock; {}",
            canonical_operation_contention_detail(shared, purpose)
        )
    })?;
    let _git_guard = shared
        .git_operation
        .lock()
        .map_err(|_| anyhow!("merge-manager Git lock was poisoned"))?;
    if canonical_adoption_has_pending_work(&shared.lock_state()?.persistent) {
        shared.block(
            format!(
                "durable canonical adoption of {expected_branch} at {expected_oid} was interrupted after integration work entered the queue"
            ),
            "withdraw the retained queued proposal, then explicitly adopt the current canonical branch and commit again",
        )?;
        return Ok(());
    }
    let observation = inspect_canonical(&shared.paths.repository_root)?;
    let normalized = normalize_commit_oid(&shared.paths.repository_root, expected_oid)?;
    if normalized != expected_oid {
        bail!("durable canonical adoption OID is not canonical");
    }
    if observation.branch != expected_branch || observation.oid != expected_oid {
        shared.block(
            format!(
                "canonical checkout changed during durable adoption: observed {} at {}, expected {} at {}",
                observation.branch, observation.oid, expected_branch, expected_oid
            ),
            "inspect the canonical checkout and explicitly adopt its current exact branch and commit",
        )?;
        return Ok(());
    }
    if !observation.clean {
        bail!(
            "canonical adoption recovery is waiting for a clean checkout: {}",
            observation
                .dirty_detail
                .as_deref()
                .unwrap_or("cleanliness check found an unspecified input")
        );
    }
    let mut state = shared.lock_state()?;
    let phase_changed = complete_canonical_adoption_locked(
        shared,
        &mut state,
        expected_branch,
        expected_oid,
        unix_millis(),
    )?;
    drop(state);
    if phase_changed {
        shared.changed.notify_all();
    }
    shared.record_event(ManagerEventKind::Diagnostic {
        message: format!(
            "recovered durable canonical adoption of {expected_branch} at {expected_oid}"
        ),
    })?;
    Ok(())
}

pub(super) fn recover_startup_scratch(shared: &Shared) -> Result<bool> {
    let _git_guard = shared
        .git_operation
        .lock()
        .map_err(|_| anyhow!("merge-manager Git lock was poisoned"))?;
    recover_startup_scratch_locked(shared)
}

pub(super) fn recover_startup_scratch_locked(shared: &Shared) -> Result<bool> {
    let (
        oid,
        pending_repair,
        exact_repair_reconstruction,
        restartable_editable_repair,
        already_blocked,
        durable_git_transaction,
    ) = {
        let state = shared.lock_state()?;
        let scratch_reconstruction_oid = match &state.persistent.phase {
            // Adoption can be the first initialized transaction. Its exact
            // durable target remains authoritative even when the preceding
            // integration snapshot does not have an OID yet.
            ManagerPhase::AdoptingCanonical { oid, .. } => Some(oid.clone()),
            _ => state.persistent.integration.oid.clone(),
        };
        let phase_operation = match &state.persistent.phase {
            ManagerPhase::RepairingInChat { operation_id, .. }
            | ManagerPhase::AwaitingRepairApproval { operation_id, .. }
            | ManagerPhase::AwaitingUnexpectedRepairDecision { operation_id, .. } => {
                Some(operation_id.as_str())
            }
            _ => None,
        };
        let active_repair = phase_operation.and_then(|operation_id| {
            state
                .persistent
                .repairs
                .iter()
                .find(|repair| repair.operation_id == operation_id)
        });
        let exact_repair_reconstruction = match active_repair {
            Some(repair) => match repair.status {
                RepairStatus::AwaitingApproval => repair
                    .resulting_oid
                    .clone()
                    .map(|resulting_oid| (resulting_oid, false)),
                RepairStatus::Approved => repair
                    .resulting_oid
                    .clone()
                    .map(|resulting_oid| (resulting_oid, true)),
                RepairStatus::Rejected => None,
                RepairStatus::AwaitingEdits
                | RepairStatus::AwaitingDecision
                | RepairStatus::Superseded => None,
            },
            None => None,
        };
        let restartable_editable_repair = active_repair
            .filter(|repair| repair.status == RepairStatus::AwaitingEdits)
            .cloned();
        (
            scratch_reconstruction_oid,
            state.persistent.repairs.iter().any(|repair| {
                matches!(
                    repair.status,
                    RepairStatus::AwaitingEdits
                        | RepairStatus::AwaitingApproval
                        | RepairStatus::AwaitingDecision
                ) || matches!(repair.status, RepairStatus::Approved)
                    && phase_operation == Some(repair.operation_id.as_str())
            }),
            exact_repair_reconstruction,
            restartable_editable_repair,
            matches!(&state.persistent.phase, ManagerPhase::Blocked { .. }),
            matches!(
                &state.persistent.phase,
                ManagerPhase::AdoptingCanonical { .. }
                    | ManagerPhase::SyncingCanonical { .. }
                    | ManagerPhase::MergingCanonical { .. }
                    | ManagerPhase::PreparingProposal { .. }
                    | ManagerPhase::RebasingProposal { .. }
                    | ManagerPhase::MergingProposal { .. }
            ),
        )
    };
    let scratch_matches = match scratch_is_same_repository(shared) {
        Ok(matches) => matches,
        Err(error) => {
            if !already_blocked {
                shared.record_event(ManagerEventKind::Waiting {
                    reason: bounded(&format!(
                        "manager scratch worktree identity could not be inspected: {error:#}; durable state was preserved and inspection will retry automatically"
                    )),
                })?;
            }
            return Ok(false);
        }
    };
    if scratch_matches {
        return Ok(true);
    }

    let scratch_is_reconstructible = match scratch_path_is_absent_or_empty(
        &shared.paths.scratch_worktree,
    ) {
        Ok(reconstructible) => reconstructible,
        Err(error) => {
            shared.record_event(ManagerEventKind::Waiting {
                reason: bounded(&format!(
                    "manager scratch path could not be inspected safely: {error:#}; durable state was preserved and inspection will retry automatically"
                )),
            })?;
            return Ok(false);
        }
    };
    if !scratch_is_reconstructible {
        if already_blocked {
            shared.record_event(ManagerEventKind::Waiting {
                reason: format!(
                    "manager remains blocked and the scratch path {} is foreign or nonempty; it will not be deleted automatically",
                    shared.paths.scratch_worktree.display()
                ),
            })?;
        } else if exact_repair_reconstruction.is_some() || restartable_editable_repair.is_some() {
            shared.record_event(ManagerEventKind::Waiting {
                reason: format!(
                    "exact durable repair is waiting because {} is a foreign or nonempty scratch path; it will not be deleted, and recovery will retry automatically after the path is corrected",
                    shared.paths.scratch_worktree.display()
                ),
            })?;
        } else if durable_git_transaction {
            shared.record_event(ManagerEventKind::Waiting {
                reason: format!(
                    "durable transaction recovery is waiting because {} is a foreign or nonempty scratch path; it will not be deleted, and exact recovery will retry automatically after the path is corrected",
                    shared.paths.scratch_worktree.display()
                ),
            })?;
        } else if pending_repair {
            shared.block(
                "manager scratch identity does not match its durable repair operation",
                format!(
                    "inspect the foreign or nonempty path at {}; it will not be deleted automatically",
                    shared.paths.scratch_worktree.display()
                ),
            )?;
        } else {
            wait_for_retryable_operation(
                shared,
                RetryableOperationKind::SynchronizeCanonical,
                None,
                oid.as_deref().unwrap_or("uninitialized"),
                &format!(
                    "manager scratch path {} is foreign or unexpectedly nonempty and will not be deleted",
                    shared.paths.scratch_worktree.display()
                ),
            )?;
        }
        return Ok(false);
    }

    let Some(oid) = oid else {
        return Ok(true);
    };
    if already_blocked {
        match scratch_path_is_absent_or_empty(&shared.paths.scratch_worktree) {
            Ok(true) => {}
            Ok(false) => {
                shared.record_event(ManagerEventKind::Waiting {
                    reason: format!(
                        "manager remains blocked and the scratch path {} is foreign or nonempty; it will not be deleted automatically",
                        shared.paths.scratch_worktree.display()
                    ),
                })?;
                return Ok(false);
            }
            Err(error) => {
                shared.record_event(ManagerEventKind::Waiting {
                    reason: bounded(&format!(
                        "blocked manager scratch path could not be inspected safely: {error:#}; durable state was preserved"
                    )),
                })?;
                return Ok(false);
            }
        }
    }
    if let Some((resulting_oid, advance_reference)) = exact_repair_reconstruction {
        match scratch_path_is_absent_or_empty(&shared.paths.scratch_worktree) {
            Ok(true) => {}
            Ok(false) => {
                shared.record_event(ManagerEventKind::Waiting {
                    reason: format!(
                        "exact durable repair is waiting because {} is a foreign or nonempty scratch path; it will not be deleted, and recovery will retry automatically after the path is corrected",
                        shared.paths.scratch_worktree.display()
                    ),
                })?;
                return Ok(false);
            }
            Err(error) => {
                shared.record_event(ManagerEventKind::Waiting {
                    reason: bounded(&format!(
                        "exact repair scratch path could not be inspected: {error:#}; retrying automatically"
                    )),
                })?;
                return Ok(false);
            }
        }
        if let Err(error) = recreate_scratch_worktree_with_reference(
            shared,
            &resulting_oid,
            advance_reference,
            false,
        ) {
            shared.record_event(ManagerEventKind::Waiting {
                reason: bounded(&format!(
                    "exact durable repair worktree could not be recreated at {resulting_oid}: {error:#}; retrying automatically"
                )),
            })?;
            return Ok(false);
        }
        return Ok(true);
    }
    if let Some(repair) = restartable_editable_repair {
        let path_is_reconstructible = match scratch_path_is_absent_or_empty(
            &shared.paths.scratch_worktree,
        ) {
            Ok(reconstructible) => reconstructible,
            Err(error) => {
                shared.record_event(ManagerEventKind::Waiting {
                    reason: bounded(&format!(
                        "editable repair scratch path could not be inspected: {error:#}; retrying automatically"
                    )),
                })?;
                return Ok(false);
            }
        };
        if !path_is_reconstructible {
            shared.record_event(ManagerEventKind::Waiting {
                reason: format!(
                    "editable repair is waiting because {} is a foreign or nonempty scratch path; it will not be deleted, and recovery will retry automatically after the path is corrected",
                    shared.paths.scratch_worktree.display()
                ),
            })?;
            return Ok(false);
        }
        if let Err(error) =
            recreate_scratch_worktree_with_reference(shared, &repair.before_oid, true, false)
        {
            shared.record_event(ManagerEventKind::Waiting {
                reason: bounded(&format!(
                    "editable repair worktree could not be reconstructed at {}: {error:#}; retrying automatically",
                    repair.before_oid
                )),
            })?;
            return Ok(false);
        }
        // The repair's work is in its chat, never in this checkout, so
        // rebuilding the checkout at the repair's base loses nothing.
        let changed = {
            let mut state = shared.lock_state()?;
            set_repair_chat_phase_locked(shared, &mut state, &repair.operation_id)?
        };
        if changed {
            shared.changed.notify_all();
        }
        shared.record_event(ManagerEventKind::Diagnostic {
            message: format!(
                "reconstructed the missing scratch checkout at repair {}'s exact base {}; its chat keeps the repair",
                repair.operation_id, repair.before_oid
            ),
        })?;
        return Ok(true);
    }
    if pending_repair {
        if !already_blocked {
            shared.block(
                "manager scratch worktree disappeared while a durable repair result still depends on it",
                format!(
                    "restore or inspect the manager worktree at {}; the daemon will preserve the durable repair instead of guessing",
                    shared.paths.scratch_worktree.display()
                ),
            )?;
        }
        return Ok(false);
    }
    if let Err(error) = recreate_scratch_worktree(shared, &oid) {
        // Preserve any reconstructed transactional phase. The worker retries
        // startup recovery on every reconciliation, so a temporary worktree
        // or ref lock cannot terminate the daemon or erase durable intent.
        shared.record_event(ManagerEventKind::Waiting {
            reason: bounded(&format!(
                "manager scratch worktree could not be recreated at {oid}: {error:#}; retrying automatically"
            )),
        })?;
        return Ok(false);
    }
    // Do not replace the recovered durable phase with a cache-prerequisite
    // wait here. Startup still has to reconcile an interrupted proposal,
    // rebase, repair, or safety block. The ordinary reconciliation pass calls
    // `ensure_shared_vm_cache` after those intents have been reconstructed and
    // can then enter the retryable prerequisite phase without stranding them.
    Ok(true)
}

pub(super) fn scratch_path_is_absent_or_empty(path: &Path) -> Result<bool> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(true),
        Err(error) => return Err(error).with_context(|| format!("inspect {}", path.display())),
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Ok(false);
    }
    let mut entries = fs::read_dir(path)
        .with_context(|| format!("inspect partial scratch directory {}", path.display()))?;
    if entries.next().transpose()?.is_some() {
        return Ok(false);
    }
    fs::remove_dir(path)
        .with_context(|| format!("remove empty partial scratch directory {}", path.display()))?;
    Ok(true)
}

pub(super) fn recover_interrupted_rebase(
    shared: &Shared,
    operation: GitOperationKind,
    proposal_id: Option<&str>,
    before_oid: &str,
    target_oid: &str,
) -> Result<()> {
    let _git_guard = shared
        .git_operation
        .lock()
        .map_err(|_| anyhow!("merge-manager Git lock was poisoned"))?;
    if operation_in_progress(&shared.paths.scratch_worktree, operation)? {
        if restore_existing_repair_phase(shared, operation, proposal_id, before_oid, target_oid)? {
            return Ok(());
        }
        let operation_id = Uuid::new_v4().to_string();
        register_conflict(
            shared,
            &operation_id,
            operation,
            proposal_id,
            before_oid,
            target_oid,
        )?;
        return Ok(());
    }

    let head = git_stdout(&shared.paths.scratch_worktree, ["rev-parse", "HEAD"])?;
    let expected_result_base = if operation == GitOperationKind::RebaseCanonical {
        target_oid
    } else {
        before_oid
    };
    if !worktree_is_clean(&shared.paths.scratch_worktree)?
        || (head != before_oid
            && !is_ancestor(&shared.paths.repository_root, expected_result_base, &head)?)
    {
        reset_scratch_to_locked(shared, before_oid)?;
        restore_interrupted_operation_for_retry(shared, proposal_id)?;
        shared.record_event(ManagerEventKind::Diagnostic {
            message: format!(
                "rolled back an incomplete {:?} transaction to exact commit {before_oid}",
                operation
            ),
        })?;
        return Ok(());
    }
    if head == before_oid {
        restore_interrupted_operation_for_retry(shared, proposal_id)?;
        return Ok(());
    }

    match operation {
        GitOperationKind::RebaseCanonical => {
            if !is_ancestor(&shared.paths.repository_root, target_oid, &head)? {
                reset_scratch_to_locked(shared, before_oid)?;
                restore_interrupted_operation_for_retry(shared, proposal_id)?;
                return Ok(());
            }
            // As for a merge of canonical, validation classifies the result.
            update_integration_reference(shared, &head)?;
            update_synced_state(shared, target_oid, &head)?;
        }
        GitOperationKind::RebaseProposal => {
            let base_oid = shared
                .lock_state()?
                .persistent
                .canonical
                .integration_base_oid
                .clone()
                .ok_or_else(|| anyhow!("recovered proposal replay has no integration base"))?;
            let proposal_id = proposal_id
                .ok_or_else(|| anyhow!("recovered proposal replay lost its proposal ID"))?;
            if stopped_as_refused(
                shared,
                proposal_id,
                &base_oid,
                before_oid,
                &head,
                "recovered proposal replay",
            )? {
                return Ok(());
            }
            update_integration_reference(shared, &head)?;
            {
                let mut state = shared.lock_state()?;
                state.persistent.integration.oid = Some(head.clone());
                invalidate_integration_validation(&mut state.persistent);
                reset_validation_failures(&mut state.persistent);
                let status = ProposalStatus::Integrated {
                    integration_oid: head.clone(),
                };
                find_proposal_mut(&mut state.persistent.proposals, proposal_id)?.status =
                    status.clone();
                shared.record_event_locked(
                    &mut state,
                    ManagerEventKind::ProposalStatusChanged {
                        proposal_id: proposal_id.to_owned(),
                        status,
                    },
                )?;
            }
            shared.changed.notify_all();
        }
        GitOperationKind::MergeCanonical
        | GitOperationKind::MergeProposal
        | GitOperationKind::MergeRepository
        | GitOperationKind::ValidationFailure
        | GitOperationKind::DeclinedDependencyLanding => unreachable!("operation is not a rebase"),
    }
    shared.set_phase(ManagerPhase::Idle)?;
    shared.record_event(ManagerEventKind::Diagnostic {
        message: format!(
            "recovered completed {:?} transaction at exact commit {head}",
            operation
        ),
    })?;
    Ok(())
}

pub(super) fn recover_interrupted_merge(
    shared: &Shared,
    operation: GitOperationKind,
    proposal_id: Option<&str>,
    before_oid: &str,
    target_oid: &str,
) -> Result<()> {
    if !matches!(
        operation,
        GitOperationKind::MergeCanonical | GitOperationKind::MergeProposal
    ) {
        bail!("attempted merge recovery for non-merge operation {operation:?}");
    }
    let _git_guard = shared
        .git_operation
        .lock()
        .map_err(|_| anyhow!("merge-manager Git lock was poisoned"))?;
    if operation_in_progress(&shared.paths.scratch_worktree, operation)? {
        if restore_existing_repair_phase(shared, operation, proposal_id, before_oid, target_oid)? {
            return Ok(());
        }
        if merge_has_unmerged_entries(&shared.paths.scratch_worktree)? {
            let operation_id = Uuid::new_v4().to_string();
            if operation == GitOperationKind::MergeProposal {
                let proposal_id = proposal_id
                    .ok_or_else(|| anyhow!("interrupted proposal merge lost its proposal ID"))?;
                let delegated = {
                    let state = shared.lock_state()?;
                    let proposal = state
                        .persistent
                        .proposals
                        .iter()
                        .find(|proposal| proposal.proposal_id == proposal_id)
                        .ok_or_else(|| anyhow!("interrupted proposal merge lost its proposal"))?;
                    delegated_repository_commits(
                        &state.persistent.integration.repositories,
                        proposal,
                    )
                };
                delegate_proposal_conflict_locked(
                    shared,
                    &operation_id,
                    proposal_id,
                    before_oid,
                    delegated,
                )?;
            } else {
                register_conflict(
                    shared,
                    &operation_id,
                    operation,
                    proposal_id,
                    before_oid,
                    target_oid,
                )?;
            }
            return Ok(());
        }
        // Git can write MERGE_HEAD before updating the index; with no unmerged entries or repair,
        // abort and retry rather than committing a stale tree.
        abort_operation_if_present(&shared.paths.scratch_worktree, operation)?;
        reset_scratch_to_locked(shared, before_oid)?;
        restore_interrupted_operation_for_retry(shared, proposal_id)?;
        shared.record_event(ManagerEventKind::Diagnostic {
            message: format!(
                "rolled back marker-only {operation:?} transaction to exact commit {before_oid}; the merge will retry"
            ),
        })?;
        return Ok(());
    }

    let head = git_stdout(&shared.paths.scratch_worktree, ["rev-parse", "HEAD"])?;
    let clean = worktree_is_clean(&shared.paths.scratch_worktree)?;
    let contains_before = is_ancestor(&shared.paths.repository_root, before_oid, &head)?;
    let contains_target = is_ancestor(&shared.paths.repository_root, target_oid, &head)?;
    if !clean || (head != before_oid && (!contains_before || !contains_target)) {
        reset_scratch_to_locked(shared, before_oid)?;
        restore_interrupted_operation_for_retry(shared, proposal_id)?;
        shared.record_event(ManagerEventKind::Diagnostic {
            message: format!(
                "rolled back an incomplete {operation:?} transaction to exact commit {before_oid}"
            ),
        })?;
        return Ok(());
    }
    if head == before_oid {
        restore_interrupted_operation_for_retry(shared, proposal_id)?;
        return Ok(());
    }
    // Asset repo work is merged and recorded with its SeedDesk commit, never after; if `head` !=
    // `integration.oid`, an unrecorded SeedDesk-only merge is re-merged with its repos, whereas a
    // recorded integration already recorded repo integrations first.
    let unrecorded_repository_work = proposal_id.is_some_and(|proposal_id| {
        shared.lock_state().is_ok_and(|state| {
            state.persistent.integration.oid.as_deref() != Some(head.as_str())
                && state.persistent.proposals.iter().any(|proposal| {
                    proposal.proposal_id == proposal_id && !proposal.repositories.is_empty()
                })
        })
    });
    if operation == GitOperationKind::MergeProposal && unrecorded_repository_work {
        reset_scratch_to_locked(shared, before_oid)?;
        restore_interrupted_operation_for_retry(shared, proposal_id)?;
        shared.record_event(ManagerEventKind::Diagnostic {
            message: format!(
                "rolled back a finished proposal merge to exact commit {before_oid}; it merges again together with its asset repository work"
            ),
        })?;
        return Ok(());
    }

    // Validation classifies the integration that canonical was merged into,
    // here as after a merge that nothing interrupted.
    if operation == GitOperationKind::MergeProposal {
        let proposal_id =
            proposal_id.ok_or_else(|| anyhow!("recovered proposal merge lost its ID"))?;
        let base_oid = shared
            .lock_state()?
            .persistent
            .canonical
            .integration_base_oid
            .clone()
            .ok_or_else(|| anyhow!("recovered proposal merge has no integration base"))?;
        if stopped_as_refused(
            shared,
            proposal_id,
            &base_oid,
            before_oid,
            &head,
            "recovered branch merge",
        )? {
            return Ok(());
        }
    }
    update_integration_reference(shared, &head)?;
    match operation {
        GitOperationKind::MergeCanonical => update_synced_state(shared, target_oid, &head)?,
        GitOperationKind::MergeProposal => {
            let proposal_id =
                proposal_id.ok_or_else(|| anyhow!("recovered proposal merge lost its ID"))?;
            let status = ProposalStatus::Integrated {
                integration_oid: head.clone(),
            };
            let mut state = shared.lock_state()?;
            state.persistent.integration.oid = Some(head.clone());
            invalidate_integration_validation(&mut state.persistent);
            reset_validation_failures(&mut state.persistent);
            find_proposal_mut(&mut state.persistent.proposals, proposal_id)?.status =
                status.clone();
            shared.record_event_locked(
                &mut state,
                ManagerEventKind::ProposalStatusChanged {
                    proposal_id: proposal_id.to_owned(),
                    status,
                },
            )?;
            drop(state);
            shared.changed.notify_all();
        }
        _ => unreachable!(),
    }
    shared.set_phase(ManagerPhase::Idle)?;
    shared.record_event(ManagerEventKind::Diagnostic {
        message: format!("recovered completed {operation:?} transaction at exact commit {head}"),
    })?;
    Ok(())
}

/// Whether a proposal merge `head` was refused for its class and undone
/// (`stop_refused_merge_locked`); only unrecorded merges are checked since recorded integration
/// commits were classified beforehand.
fn stopped_as_refused(
    shared: &Shared,
    proposal_id: &str,
    canonical_base: &str,
    before_oid: &str,
    head: &str,
    label: &str,
) -> Result<bool> {
    let (recorded_head, documentation_only) = {
        let state = shared.lock_state()?;
        let recorded_head = state.persistent.integration.oid.as_deref() == Some(head);
        let documentation_only = state
            .persistent
            .proposals
            .iter()
            .find(|proposal| proposal.proposal_id == proposal_id)
            .is_some_and(|proposal| proposal.documentation_only);
        (recorded_head, documentation_only)
    };
    if recorded_head {
        return Ok(false);
    }
    let refusal = match require_range_within_class(
        &shared.paths.repository_root,
        canonical_base,
        head,
        label,
        batch_allowance(shared)?,
    ) {
        Ok(_) if documentation_only => {
            beyond_approved_markdown(&shared.paths.repository_root, before_oid, head, label)?
        }
        Ok(_) => None,
        Err(error) => Some(class_refusal(error)?),
    };
    let Some(refusal) = refusal else {
        return Ok(false);
    };
    stop_refused_merge_locked(shared, proposal_id, canonical_base, before_oid, &refusal)?;
    Ok(true)
}

/// Stop for a person only when an accepted repair's result is refused for its class (other failures
/// retry); the repair ends untaken so resuming recreates it.
fn stop_refused_repair(shared: &Shared, repair: &RepairRecord, taken: Result<()>) -> Result<()> {
    let Err(error) = taken else {
        return Ok(());
    };
    let refusal = class_refusal(error)?;
    let reason = format!("the repaired commit {}", refusal.explanation());
    {
        let _git_guard = shared
            .git_operation
            .lock()
            .map_err(|_| anyhow!("merge-manager Git lock was poisoned"))?;
        let integration_oid = shared
            .lock_state()?
            .persistent
            .integration
            .oid
            .clone()
            .unwrap_or_else(|| repair.before_oid.clone());
        reset_scratch_to_locked(shared, &integration_oid)?;
        let mut state = shared.lock_state()?;
        find_repair_mut(&mut state.persistent.repairs, &repair.operation_id)?.status =
            RepairStatus::Superseded;
        if let Some(proposal_id) = &repair.proposal_id {
            let status = ProposalStatus::Blocked {
                reason: bounded(&format!("The merge was stopped: {reason}")),
            };
            find_proposal_mut(&mut state.persistent.proposals, proposal_id)?.status =
                status.clone();
            shared.record_event_locked(
                &mut state,
                ManagerEventKind::ProposalStatusChanged {
                    proposal_id: proposal_id.clone(),
                    status,
                },
            )?;
        } else {
            shared.persist_locked(&state)?;
        }
    }
    shared.block(
        reason,
        "resume the Merge Manager to have the repair made again",
    )
}

pub(super) fn restore_interrupted_operation_for_retry(
    shared: &Shared,
    proposal_id: Option<&str>,
) -> Result<()> {
    let mut state = shared.lock_state()?;
    let mut proposal_changed = false;
    if let Some(proposal_id) = proposal_id {
        let proposal = find_proposal_mut(&mut state.persistent.proposals, proposal_id)?;
        if proposal.status == ProposalStatus::Integrating {
            proposal.status = ProposalStatus::Queued;
            proposal_changed = true;
            shared.record_event_locked(
                &mut state,
                ManagerEventKind::ProposalStatusChanged {
                    proposal_id: proposal_id.to_owned(),
                    status: ProposalStatus::Queued,
                },
            )?;
        }
    }
    let phase_changed = shared.set_phase_locked(&mut state, ManagerPhase::Idle)?;
    drop(state);
    if proposal_changed || phase_changed {
        shared.changed.notify_all();
    }
    Ok(())
}

pub(super) fn restore_existing_repair_phase(
    shared: &Shared,
    operation: GitOperationKind,
    proposal_id: Option<&str>,
    before_oid: &str,
    target_oid: &str,
) -> Result<bool> {
    let existing = {
        let state = shared.lock_state()?;
        state
            .persistent
            .repairs
            .iter()
            .find(|repair| {
                repair.operation == operation
                    && repair.proposal_id.as_deref() == proposal_id
                    && repair.before_oid == before_oid
                    && repair.target_oid == target_oid
                    && repair.status == RepairStatus::AwaitingEdits
            })
            .map(|repair| repair.operation_id.clone())
    };
    let Some(operation_id) = existing else {
        return Ok(false);
    };
    // The chat carries the conflict; the manager's own stopped operation is
    // abandoned the next time the repair is reconciled.
    let changed = {
        let mut state = shared.lock_state()?;
        set_repair_chat_phase_locked(shared, &mut state, &operation_id)?
    };
    if changed {
        shared.changed.notify_all();
    }
    Ok(true)
}
