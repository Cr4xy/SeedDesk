use super::*;

pub(super) fn worker_loop(shared: Arc<Shared>) -> Result<()> {
    let mut observed_generation = 0;
    let mut due = seeddesk_core::clock::behaviour();
    loop {
        {
            let state = shared.lock_state()?;
            let (mut state, _) = seeddesk_wait::wait_condvar_until(
                &shared.changed,
                state,
                &|| {
                    let timeout = due.saturating_duration_since(seeddesk_core::clock::behaviour());
                    (!timeout.is_zero()).then_some(timeout)
                },
                |state| {
                    state.shutdown
                        || state.reconcile_generation != observed_generation
                        || seeddesk_core::clock::behaviour() >= due
                },
            );
            if state.shutdown {
                return Ok(());
            }
            observed_generation = state.reconcile_generation;
            due = schedule_reconcile_interval(
                &mut state,
                seeddesk_core::clock::behaviour(),
                unix_millis(),
            );
        }

        let again = match reconcile_once(&shared) {
            Ok(again) => again,
            Err(error) => {
                if shared.is_shutdown()? {
                    false
                } else if launcher_lock_contention(&error) {
                    handle_launcher_lock_contention(&shared)?;
                    false
                } else if canonical_observation_contention(&error) {
                    handle_canonical_observation_contention(&shared)?;
                    false
                } else if canonical_checkout_busy(&error) {
                    handle_busy_canonical(&shared, &error)?;
                    false
                } else {
                    match normalize_failed_reconciliation(&shared) {
                        // A final refusal stays one however often it is
                        // asked again, so it stops for a person.
                        Ok(true) if !error.is::<ClassRefusal>() => {
                            shared.record_event(ManagerEventKind::Waiting {
                                reason: bounded(&format!(
                                    "reconciliation operation failed but its exact durable intent was recovered safely: {error:#}; retrying automatically"
                                )),
                            })?;
                        }
                        Ok(_) => {
                            let already_blocked = matches!(
                                shared.lock_state()?.persistent.phase,
                                ManagerPhase::Blocked { .. }
                            );
                            if !already_blocked {
                                shared.block(
                                    format!("reconciliation failed: {error:#}"),
                                    "inspect the recent manager log, correct the condition, then run seeddesk-merge-manager resume",
                                )?;
                            }
                        }
                        Err(normalization_error) => {
                            shared.block(
                                format!(
                                    "reconciliation failed: {error:#}; transaction recovery also failed: {normalization_error:#}"
                                ),
                                "inspect the recent manager log and preserved transaction worktree before explicitly resuming",
                            )?;
                        }
                    }
                    false
                }
            }
        };
        {
            let mut state = shared.lock_state()?;
            if schedule_after_reconciliation(
                &mut state,
                &mut due,
                again,
                seeddesk_core::clock::behaviour(),
                unix_millis(),
            ) {
                shared.changed.notify_all();
            }
        }
        if !again
            && shared
                .canonical_lock_contended
                .swap(false, Ordering::AcqRel)
        {
            let _ = watch_canonical_lock_free(Arc::clone(&shared));
        }
    }
}

const CANONICAL_LOCK_WATCH: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("merge_manager.canonical_lock_watch");

/// Spawn at most one watcher waiting on `seeddesk_wait::lock_free` for the
/// cross-process canonical-operation lock, waking reconciliation immediately
/// on release instead of sleeping out the 60-second reconcile interval.
pub(super) fn watch_canonical_lock_free(shared: Arc<Shared>) -> bool {
    if shared
        .canonical_lock_watcher_active
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return false;
    }
    struct ActiveGuard(Arc<Shared>);
    impl Drop for ActiveGuard {
        fn drop(&mut self) {
            self.0
                .canonical_lock_watcher_active
                .store(false, Ordering::Release);
        }
    }
    let watched = Arc::clone(&shared);
    let spawned = thread::Builder::new()
        .name("mm-canonical-lock-watch".to_owned())
        .spawn(move || {
            let _guard = ActiveGuard(Arc::clone(&watched));
            let deadline = CANONICAL_LOCK_WATCH.within(RECONCILE_INTERVAL);
            if matches!(
                seeddesk_wait::lock_free(&watched.paths.canonical_operation_lock_path, &deadline),
                Ok(true)
            ) && !watched.is_shutdown().unwrap_or(true)
            {
                let _ = watched.wake("canonical-operation lock released");
            }
        });
    if spawned.is_err() {
        shared
            .canonical_lock_watcher_active
            .store(false, Ordering::Release);
        return false;
    }
    true
}

/// Scheduling belongs to RuntimeState, so it never writes durable state.
pub(super) fn schedule_reconcile_interval(
    state: &mut RuntimeState,
    now: Instant,
    now_unix_ms: u64,
) -> Instant {
    state.next_reconcile_unix_ms = now_unix_ms
        .saturating_add(u64::try_from(RECONCILE_INTERVAL.as_millis()).unwrap_or(u64::MAX));
    now + RECONCILE_INTERVAL
}

pub(super) fn schedule_after_reconciliation(
    state: &mut RuntimeState,
    due: &mut Instant,
    again: bool,
    now: Instant,
    now_unix_ms: u64,
) -> bool {
    if let ManagerPhase::WaitingForRepairCapacity {
        retry_not_before_unix_ms,
        ..
    } = state.persistent.phase
    {
        *due = now + Duration::from_millis(retry_not_before_unix_ms.saturating_sub(now_unix_ms));
        state.next_reconcile_unix_ms = retry_not_before_unix_ms;
    } else if phase_waits_for_timer_or_user(&state.persistent.phase) {
        // Retry delay starts after the operation ends. Explicit Wake still
        // advances reconcile_generation and bypasses the deadline.
        *due = schedule_reconcile_interval(state, now, now_unix_ms);
    } else if again {
        state.reconcile_generation = state.reconcile_generation.saturating_add(1);
        state.next_reconcile_unix_ms = now_unix_ms;
        return true;
    }
    false
}

pub(super) fn current_phase_has_durable_retry_intent(shared: &Shared) -> Result<bool> {
    let state = shared.lock_state()?;
    Ok(state.persistent.phase.is_transactional()
        || durable_git_recovery_needed(&state.persistent)
        || matches!(
            state.persistent.phase,
            ManagerPhase::RepairingInChat { .. }
                | ManagerPhase::AwaitingRepairApproval { .. }
                | ManagerPhase::AwaitingUnexpectedRepairDecision { .. }
                | ManagerPhase::WaitingForValidationPrerequisite { .. }
                | ManagerPhase::WaitingForRepairCapacity { .. }
                | ManagerPhase::ReadyToLand { .. }
                | ManagerPhase::Paused { .. }
                | ManagerPhase::Blocked { .. }
                | ManagerPhase::ShuttingDown
        ))
}

pub(super) fn handle_launcher_lock_contention(shared: &Shared) -> Result<()> {
    if !current_phase_has_durable_retry_intent(shared)? {
        shared.set_phase(ManagerPhase::Idle)?;
    }
    shared.record_event(ManagerEventKind::Waiting {
        reason: "SeedDesk launcher lock is busy; publication/query will retry on the next reconciliation without discarding any durable transaction intent".to_owned(),
    })?;
    Ok(())
}

pub(super) fn handle_canonical_observation_contention(shared: &Shared) -> Result<()> {
    if !current_phase_has_durable_retry_intent(shared)? {
        shared.set_phase(ManagerPhase::Idle)?;
    }
    shared.record_event(ManagerEventKind::Waiting {
        reason: "canonical checkout changed during observation; retrying without adopting a mixed snapshot or discarding any durable transaction intent".to_owned(),
    })?;
    Ok(())
}

pub(super) fn handle_busy_canonical(shared: &Shared, error: &anyhow::Error) -> Result<()> {
    if current_phase_has_durable_retry_intent(shared)? {
        shared.record_event(ManagerEventKind::Waiting {
            reason: format!(
                "{error:#}; finish or abort it in the canonical checkout; the exact durable transaction phase was retained"
            ),
        })?;
        Ok(())
    } else {
        wait_for_busy_canonical(shared, error)
    }
}

pub(super) fn phase_waits_for_timer_or_user(phase: &ManagerPhase) -> bool {
    matches!(
        phase,
        ManagerPhase::ReadyToLand { .. }
            | ManagerPhase::RepairingInChat { .. }
            | ManagerPhase::AwaitingUnexpectedRepairDecision { .. }
            | ManagerPhase::WaitingForValidationPrerequisite { .. }
            | ManagerPhase::WaitingForRepairCapacity { .. }
            | ManagerPhase::WaitingForRetryableOperation { .. }
    )
}

pub(super) fn normalize_failed_reconciliation(shared: &Shared) -> Result<bool> {
    // Reuse restart reconciliation on in-process errors so durable intent isn't erased by Blocked.
    let (retryable_intent, phase_changed) = {
        let mut state = shared.lock_state()?;
        let retryable_intent = matches!(
            state.persistent.phase,
            ManagerPhase::AdoptingCanonical { .. }
                | ManagerPhase::SyncingCanonical { .. }
                | ManagerPhase::MergingCanonical { .. }
                | ManagerPhase::PreparingProposal { .. }
                | ManagerPhase::RebasingProposal { .. }
                | ManagerPhase::MergingProposal { .. }
                | ManagerPhase::Validating { .. }
                | ManagerPhase::Landing { .. }
                | ManagerPhase::PublishingCanonical { .. }
                | ManagerPhase::RepairingInChat { .. }
                | ManagerPhase::AwaitingRepairApproval { .. }
                | ManagerPhase::AwaitingUnexpectedRepairDecision { .. }
                | ManagerPhase::WaitingForRepairCapacity { .. }
        );
        let previous_phase = state.persistent.phase.clone();
        recover_interrupted_phase(&mut state.persistent);
        let recovered_phase = std::mem::replace(&mut state.persistent.phase, previous_phase);
        let phase_changed = shared.set_phase_locked(&mut state, recovered_phase)?;
        (retryable_intent, phase_changed)
    };
    if phase_changed {
        shared.changed.notify_all();
    }
    if !recover_startup_scratch(shared)? {
        return Ok(retryable_intent);
    }
    if let Err(error) = recover_interrupted_git_transaction(shared) {
        let recovered_safely = !matches!(
            shared.lock_state()?.persistent.phase,
            ManagerPhase::Blocked { .. }
        );
        if retryable_intent && recovered_safely && !error.is::<ClassRefusal>() {
            shared.record_event(ManagerEventKind::Waiting {
                reason: bounded(&format!(
                    "durable transaction recovery is temporarily unavailable: {error:#}; exact intent was retained for the next iteration"
                )),
            })?;
            return Ok(true);
        }
        return Err(error);
    }
    let recovered_safely = !matches!(
        shared.lock_state()?.persistent.phase,
        ManagerPhase::Blocked { .. }
    );
    Ok(retryable_intent && recovered_safely)
}

pub(super) fn launcher_lock_contention(error: &anyhow::Error) -> bool {
    let held = format!("the SeedDesk launch-operation lock {LAUNCH_OPERATION_LOCK_PATH} is held");
    error.chain().any(|cause| cause.to_string().contains(&held))
}

pub(super) fn canonical_observation_contention(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .to_string()
            .contains("canonical checkout changed during observation")
    })
}

pub(super) fn canonical_checkout_busy(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .to_string()
            .contains("canonical checkout busy with in-progress")
    })
}

pub(super) fn canonical_observation_is_contradictory(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        let message = cause.to_string();
        message.contains("canonical checkout must remain on a branch")
            || message.contains("canonical branch")
    })
}

pub(super) fn wait_for_busy_canonical(shared: &Shared, error: &anyhow::Error) -> Result<()> {
    let integration_oid = shared.lock_state()?.persistent.integration.oid.clone();
    if let Some(integration_oid) = integration_oid {
        shared.wait_in_phase_once(
            ManagerPhase::WaitingForCleanCheckout { integration_oid },
            format!("{error:#}; finish or abort it in the canonical checkout"),
        )?;
    } else {
        // Before the integration reference has been initialized there is no
        // candidate OID to display, but the condition remains retryable.
        shared.set_phase(ManagerPhase::Idle)?;
        shared.record_event(ManagerEventKind::Waiting {
            reason: format!("{error:#}; finish or abort it in the canonical checkout"),
        })?;
    }
    Ok(())
}

pub(super) fn resume_repair_after_capacity_wait(shared: &Shared) -> Result<bool> {
    let (operation_id, retry_not_before_unix_ms) = {
        let state = shared.lock_state()?;
        let ManagerPhase::WaitingForRepairCapacity {
            operation_id,
            retry_not_before_unix_ms,
            ..
        } = &state.persistent.phase
        else {
            return Ok(false);
        };
        (operation_id.clone(), *retry_not_before_unix_ms)
    };
    let now_unix_ms = unix_millis();
    if now_unix_ms < retry_not_before_unix_ms {
        return Ok(false);
    }
    let mut state = shared.lock_state()?;
    if !matches!(
        &state.persistent.phase,
        ManagerPhase::WaitingForRepairCapacity {
            operation_id: current,
            retry_not_before_unix_ms: current_deadline,
            ..
        } if current == &operation_id && *current_deadline == retry_not_before_unix_ms
    ) {
        return Ok(true);
    }
    let repair = find_repair_mut(&mut state.persistent.repairs, &operation_id)?;
    if repair.status != RepairStatus::AwaitingEdits {
        bail!("capacity wait no longer names an editable repair");
    }
    repair.exhausted_terminal_models.clear();
    repair.unknown_usage_terminal_failures.clear();
    repair.instruction_id = None;
    // Re-evaluates launch readiness from current readings and provider choices; per-account
    // out-of-usage refusals intentionally outlive the marks cleared above until their reset time,
    // regardless of updated usage readings.
    set_repair_chat_phase_locked(shared, &mut state, &operation_id)?;
    drop(state);
    shared.changed.notify_all();
    Ok(true)
}

pub(super) fn reconcile_once(shared: &Shared) -> Result<bool> {
    {
        let state = shared.lock_state()?;
        if state.shutdown {
            return Ok(false);
        }
        drop(state);
        if let Err(error) = schedule_archived_mutator_workspace_cleanup(shared) {
            eprintln!("merge-manager could not inspect archived Mutator workspaces: {error:#}");
        }
        if let Err(error) = schedule_absent_mutator_worktree_metadata_cleanup(shared) {
            eprintln!(
                "merge-manager could not inspect absent Mutator worktree metadata: {error:#}"
            );
        }
        if let Err(error) = synchronize_proposal_references(shared) {
            shared.record_event(ManagerEventKind::Waiting {
                reason: bounded(&format!(
                    "proposal retention references could not be reconciled: {error:#}; retrying automatically"
                )),
            })?;
            return Ok(false);
        }
        let state = shared.lock_state()?;
        let durable_git_recovery = durable_git_recovery_needed(&state.persistent);
        drop(state);
        // Establishes ownership of the private scratch path on every iteration—even in Idle or
        // initial setup before an integration OID exists—before any Git command can reset or mutate
        // it.
        if !recover_startup_scratch(shared)? {
            return Ok(false);
        }
        // Re-read persistent state because recover_startup_scratch can supersede a repair and
        // change durable_git_recovery_needed.
        if durable_git_recovery && durable_git_recovery_needed(&shared.lock_state()?.persistent) {
            recover_interrupted_git_transaction(shared)?;
            return Ok(true);
        }
        let state = shared.lock_state()?;
        if matches!(state.persistent.phase, ManagerPhase::Blocked { .. })
            && !source_landing_recovery_needed(&state.persistent)
        {
            return Ok(false);
        }
    }
    {
        let mut state = shared.lock_state()?;
        if matches!(state.persistent.phase, ManagerPhase::Blocked { .. })
            && !source_landing_recovery_needed(&state.persistent)
        {
            return Ok(false);
        }
        if matches!(
            state.persistent.phase,
            ManagerPhase::AwaitingUnexpectedRepairDecision { .. }
        ) {
            return Ok(false);
        }
        if let Some(reason) = &state.persistent.pause_requested {
            let phase = ManagerPhase::Paused {
                reason: reason.clone(),
            };
            if state.persistent.phase == phase {
                return Ok(false);
            }
            let changed = shared.set_phase_locked(&mut state, phase)?;
            drop(state);
            if changed {
                shared.changed.notify_all();
            }
            return Ok(false);
        }
        if let ManagerPhase::AwaitingRepairApproval { operation_id, .. } = &state.persistent.phase {
            let operation_id = operation_id.clone();
            drop(state);
            automatically_accept_repair(shared, &operation_id)?;
            return Ok(true);
        }
        if matches!(
            state.persistent.phase,
            ManagerPhase::WaitingForRepairCapacity { .. }
        ) {
            drop(state);
            return resume_repair_after_capacity_wait(shared);
        }
        if matches!(state.persistent.phase, ManagerPhase::RepairingInChat { .. }) {
            drop(state);
            return reconcile_repair_chat(shared);
        }
    }

    // Keep stable waiting phase during timed re-inspection to avoid emitting spurious
    // InspectingCanonical transitions.
    let keep_stable_phase = {
        let state = shared.lock_state()?;
        matches!(
            state.persistent.phase,
            ManagerPhase::WaitingForCleanCheckout { .. }
        ) || (matches!(state.persistent.phase, ManagerPhase::ReadyToLand { .. })
            && state
                .dependency_approval
                .as_ref()
                .is_some_and(|question| question.holding))
    };
    if !keep_stable_phase {
        shared.set_phase(ManagerPhase::InspectingCanonical)?;
    }
    let observation = match inspect_canonical(&shared.paths.repository_root) {
        Ok(observation) => observation,
        Err(error)
            if canonical_observation_contention(&error)
                || canonical_checkout_busy(&error)
                || canonical_observation_is_contradictory(&error) =>
        {
            return Err(error);
        }
        Err(error) => {
            let oid = shared
                .lock_state()?
                .persistent
                .integration
                .oid
                .clone()
                .unwrap_or_else(|| "unknown".to_owned());
            wait_for_retryable_operation(
                shared,
                RetryableOperationKind::InspectCanonical,
                None,
                &oid,
                &format!("canonical checkout could not be inspected: {error:#}"),
            )?;
            return Ok(false);
        }
    };
    observe_canonical(shared, &observation)?;
    let state = shared.lock_state()?;
    if matches!(state.persistent.phase, ManagerPhase::Blocked { .. })
        && !source_landing_recovery_needed(&state.persistent)
    {
        return Ok(false);
    }
    drop(state);
    match reconcile_pending_source_landing(shared, &observation)? {
        LandingProgress::Progressed => return Ok(true),
        LandingProgress::Halted => return Ok(false),
        LandingProgress::NotNeeded => {}
    }
    match initialize_integration_if_needed(shared, &observation)? {
        IntegrationInitializationProgress::Progressed => {
            shared.set_phase(ManagerPhase::Idle)?;
            return Ok(true);
        }
        IntegrationInitializationProgress::Waiting => return Ok(false),
        IntegrationInitializationProgress::Ready => {}
    }
    // Interrupted asset repository landings, pushes that are due and finished
    // repository integrations come before anything that could need them.
    maintain_repositories(shared)?;
    // Diagnose chat-owned conflicts before canonical sync so a dirty canonical checkout or lock
    // doesn't stall them.
    if reconcile_chat_owned_conflicts(shared)? {
        return Ok(true);
    }
    match synchronize_canonical(shared, &observation)? {
        CanonicalSynchronizationProgress::Progressed => return Ok(true),
        CanonicalSynchronizationProgress::Halted => return Ok(false),
        CanonicalSynchronizationProgress::NotNeeded => {}
    }
    // What an asset repository's clone branch or remote gained elsewhere is
    // taken into its integration the same way, before anything lands there.
    match synchronize_repositories(shared)? {
        CanonicalSynchronizationProgress::Progressed => return Ok(true),
        CanonicalSynchronizationProgress::Halted => return Ok(false),
        CanonicalSynchronizationProgress::NotNeeded => {}
    }
    {
        let mut state = shared.lock_state()?;
        let stale = state.dependency_approval.as_ref().is_some_and(|question| {
            state.persistent.integration.oid.as_deref() != Some(question.commit_oid.as_str())
        });
        if stale && clear_dependency_approval_locked(shared, &mut state)? {
            drop(state);
            shared.changed.notify_all();
        }
    }
    // Land validated checkpoint before merging newly arrived approvals, which would advance HEAD
    // and invalidate validation.
    match land_if_ready(shared, &observation)? {
        LandingProgress::Progressed => return Ok(true),
        LandingProgress::Halted => return Ok(false),
        LandingProgress::NotNeeded => {}
    }
    match integrate_next_proposal(shared)? {
        ProposalIntegrationProgress::Progressed => return Ok(true),
        ProposalIntegrationProgress::Halted => return Ok(false),
        ProposalIntegrationProgress::NotNeeded => {}
    }
    match validate_if_needed(shared)? {
        ValidationProgress::Progressed => return Ok(true),
        ValidationProgress::Waiting => return Ok(false),
        ValidationProgress::NotNeeded => {}
    }
    shared.set_phase(ManagerPhase::Idle)?;
    Ok(false)
}

pub(super) fn durable_git_recovery_needed(state: &PersistentState) -> bool {
    if matches!(
        state.phase,
        ManagerPhase::AdoptingCanonical { .. }
            | ManagerPhase::SyncingCanonical { .. }
            | ManagerPhase::MergingCanonical { .. }
            | ManagerPhase::PreparingProposal { .. }
            | ManagerPhase::RebasingProposal { .. }
            | ManagerPhase::MergingProposal { .. }
    ) {
        return true;
    }
    let operation_id = match &state.phase {
        ManagerPhase::RepairingInChat { operation_id, .. }
        | ManagerPhase::AwaitingRepairApproval { operation_id, .. }
        | ManagerPhase::AwaitingUnexpectedRepairDecision { operation_id, .. } => operation_id,
        _ => return false,
    };
    state.repairs.iter().any(|repair| {
        repair.operation_id == *operation_id
            && matches!(
                repair.status,
                RepairStatus::AwaitingApproval | RepairStatus::Approved
            )
    })
}

pub(super) fn source_landing_recovery_needed(state: &PersistentState) -> bool {
    state.pending_landing.is_some()
}

/// `git rebase --apply` detaches HEAD before writing `rebase-apply`; wait this long before treating
/// detached HEAD as user-left.
const CANONICAL_DETACHED_PATIENCE: Duration = Duration::from_secs(10);
const CANONICAL_DETACHED: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("merge_manager.canonical_detached");

/// Notified whenever inspection begins waiting for a detached canonical
/// checkout to change, so a test can change it at exactly that moment.
#[cfg(test)]
pub(super) static CANONICAL_DETACHED_AWAITED: seeddesk_wait::Signal = seeddesk_wait::Signal::new();

pub(super) fn inspect_canonical(repository: &Path) -> Result<CanonicalObservation> {
    // Watched before the first look, so a change between a look and the wait
    // after it is never missed.
    let git_directory = PathBuf::from(git_stdout(repository, ["rev-parse", "--absolute-git-dir"])?);
    let changes = seeddesk_wait::Changes::of(&git_directory)
        .with_context(|| format!("watch canonical Git directory {}", git_directory.display()))?;
    let mut detached: Option<(String, seeddesk_core::clock::Until)> = None;
    let mut attempt = 0;
    loop {
        let git_operation = canonical_git_operation_in(&git_directory)?;
        let branch_output = run_git(repository, ["symbolic-ref", "--quiet", "--short", "HEAD"])?;
        if !branch_output.status.success() {
            let operation = git_operation.or(canonical_git_operation_in(&git_directory)?);
            if let Some(operation) = operation {
                bail!(
                    "canonical checkout busy with in-progress {operation}; its branch is temporarily unavailable"
                );
            }
            // Detached, and nothing says why yet. Look again when the Git
            // directory changes; only a standstill at one commit for the
            // whole patience is a checkout a person left detached.
            let oid = git_stdout(repository, ["rev-parse", "HEAD"])?;
            if detached.as_ref().is_none_or(|(seen, _)| *seen != oid) {
                detached = Some((oid, CANONICAL_DETACHED.within(CANONICAL_DETACHED_PATIENCE)));
            }
            let (oid, patience) = detached.as_ref().expect("recorded above");
            #[cfg(test)]
            CANONICAL_DETACHED_AWAITED.notify();
            if changes
                .wait(patience)
                .context("wait for the detached canonical checkout to change")?
            {
                continue;
            }
            // Re-read git operation marker after timeout to avoid marker/symbolic-ref race during
            // rebase.
            if let Some(operation) = canonical_git_operation_in(&git_directory)? {
                bail!(
                    "canonical checkout busy with in-progress {operation}; its branch is temporarily unavailable"
                );
            }
            bail!(
                "canonical checkout must remain on a branch; it stood detached at {oid} with no Git operation in progress for {} seconds: {}",
                CANONICAL_DETACHED_PATIENCE.as_secs(),
                summarize_git_output(&branch_output)
            );
        }
        detached = None;
        let branch = branch_output.stdout.trim().to_owned();
        validate_git_branch_name(repository, &branch)?;
        let oid = git_stdout(repository, ["rev-parse", "HEAD"])?;
        let tracked_and_untracked_clean = worktree_is_clean(repository)?;
        let clean = git_operation.is_none() && tracked_and_untracked_clean;
        let dirty_detail = if let Some(operation) = &git_operation {
            Some(format!(
                "canonical Git operation is in progress ({operation})"
            ))
        } else if !tracked_and_untracked_clean {
            Some("tracked, staged, or untracked files are present".to_owned())
        } else {
            None
        };
        let git_operation_after = canonical_git_operation_in(&git_directory)?;
        let branch_after_output =
            run_git(repository, ["symbolic-ref", "--quiet", "--short", "HEAD"])?;
        if !branch_after_output.status.success() {
            if let Some(operation) = git_operation_after {
                bail!(
                    "canonical checkout busy with in-progress {operation}; its branch is temporarily unavailable"
                );
            }
            bail!("canonical checkout changed during observation");
        }
        let branch_after = branch_after_output.stdout.trim().to_owned();
        let oid_after = git_stdout(repository, ["rev-parse", "HEAD"])?;
        if branch == branch_after && oid == oid_after && git_operation == git_operation_after {
            return Ok(CanonicalObservation {
                branch,
                oid,
                clean,
                dirty_detail,
            });
        }
        // A checkout that keeps moving is asked about again later, by the
        // caller's own retry, rather than waited out here.
        attempt += 1;
        if attempt == 8 {
            bail!("canonical checkout changed during observation");
        }
        thread::yield_now();
    }
}

pub(super) fn inspect_canonical_for_retry(
    shared: &Shared,
    operation: RetryableOperationKind,
    oid: &str,
) -> Result<Option<CanonicalObservation>> {
    match inspect_canonical(&shared.paths.repository_root) {
        Ok(observation) => Ok(Some(observation)),
        Err(error) if canonical_observation_is_contradictory(&error) => Err(error),
        Err(error) => {
            wait_for_retryable_operation(
                shared,
                operation,
                None,
                oid,
                &format!("canonical checkout could not be inspected: {error:#}"),
            )?;
            Ok(None)
        }
    }
}

pub(super) fn canonical_git_operation(repository: &Path) -> Result<Option<String>> {
    let git_directory = PathBuf::from(git_stdout(repository, ["rev-parse", "--absolute-git-dir"])?);
    canonical_git_operation_in(&git_directory)
}

pub(super) fn canonical_git_operation_in(git_directory: &Path) -> Result<Option<String>> {
    const MARKERS: &[(&str, &str)] = &[
        ("MERGE_HEAD", "merge (MERGE_HEAD)"),
        ("CHERRY_PICK_HEAD", "cherry-pick (CHERRY_PICK_HEAD)"),
        ("REVERT_HEAD", "revert (REVERT_HEAD)"),
        ("rebase-merge", "interactive rebase (rebase-merge)"),
        ("rebase-apply", "rebase/git-am (rebase-apply)"),
        ("sequencer", "sequencer"),
        ("BISECT_LOG", "bisect (BISECT_LOG)"),
        ("AM_HEAD", "git-am (AM_HEAD)"),
    ];
    for (marker, description) in MARKERS {
        let path = git_directory.join(marker);
        match fs::symlink_metadata(&path) {
            Ok(_) => return Ok(Some((*description).to_owned())),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("inspect canonical Git operation marker {}", path.display())
                });
            }
        }
    }
    Ok(None)
}

pub(super) fn observe_canonical(shared: &Shared, observation: &CanonicalObservation) -> Result<()> {
    {
        let mut state = shared.lock_state()?;
        if let Some(expected_branch) = state.persistent.canonical.branch.clone() {
            if expected_branch != observation.branch {
                drop(state);
                shared.block(
                    format!(
                        "canonical checkout switched from branch {expected_branch} to {}",
                        observation.branch
                    ),
                    "finish or withdraw all pending proposals, then explicitly adopt the new canonical branch",
                )?;
                return Ok(());
            }
        } else {
            state.persistent.canonical.branch = Some(observation.branch.clone());
        }
        state.persistent.canonical.observed_oid = Some(observation.oid.clone());
        state.persistent.canonical.clean = observation.clean;
        state.persistent.canonical.observed_unix_ms = Some(unix_millis());
        shared.persist_locked(&state)?;
    }
    shared.record_event(ManagerEventKind::CanonicalObserved {
        branch: observation.branch.clone(),
        oid: observation.oid.clone(),
        clean: observation.clean,
    })?;
    Ok(())
}

pub(super) fn uninitialized_scratch_can_follow_canonical(state: &PersistentState) -> bool {
    state.canonical.integration_base_oid.is_none()
        && state.integration.oid.is_none()
        && state.integration.validated_oid.is_none()
        && state.integration.pending_publication_oid.is_none()
        && state.integration.prepared_candidate_id.is_none()
        && state.integration.expected_canonical_candidate_id.is_none()
        && state.integration.validation.is_none()
        && state.pending_landing.is_none()
        && state.repairs.is_empty()
        && state.proposals.iter().all(|proposal| {
            matches!(
                proposal.status,
                ProposalStatus::AwaitingApproval
                    | ProposalStatus::Queued
                    | ProposalStatus::Withdrawn
                    | ProposalStatus::Blocked { .. }
                    | ProposalStatus::Landed { .. }
            )
        })
}
