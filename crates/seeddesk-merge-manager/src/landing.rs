use super::*;

/// Resolve the write-ahead record for a source-only landing after a daemon
/// restart or an ambiguous Git result. Only the exact before/after endpoints
/// are accepted; publication state and controller availability are irrelevant.
pub(super) fn reconcile_pending_source_landing(
    shared: &Shared,
    observation: &CanonicalObservation,
) -> Result<LandingProgress> {
    let (pending, expected_branch) = {
        let state = shared.lock_state()?;
        (
            state.persistent.pending_landing.as_ref().cloned(),
            state.persistent.canonical.branch.clone(),
        )
    };
    let Some(pending) = pending else {
        return Ok(LandingProgress::NotNeeded);
    };

    // Manual Git commands bypass canonical-operation lock; re-inspect canonical before consuming
    // pending landing state.
    let confirmed = match inspect_canonical(&shared.paths.repository_root) {
        Ok(confirmed) => confirmed,
        Err(error) => {
            wait_for_retryable_operation(
                shared,
                RetryableOperationKind::InspectCanonical,
                None,
                &pending.to_oid,
                &format!(
                    "canonical checkout could not be rechecked while resolving an interrupted landing: {error:#}"
                ),
            )?;
            return Ok(LandingProgress::Halted);
        }
    };
    if &confirmed != observation {
        wait_for_retryable_operation(
            shared,
            RetryableOperationKind::InspectCanonical,
            None,
            &pending.to_oid,
            &format!(
                "canonical checkout changed while interrupted landing {} was being classified; retained its exact endpoint record for a fresh observation",
                pending.to_oid
            ),
        )?;
        return Ok(LandingProgress::Halted);
    }
    if expected_branch.as_deref() != Some(confirmed.branch.as_str()) {
        shared.block(
            format!(
                "canonical checkout switched branches while landing {} was interrupted; observed {}",
                pending.to_oid, confirmed.branch
            ),
            "restore the recorded canonical branch or inspect the exact landing intent before explicitly resuming",
        )?;
        return Ok(LandingProgress::Halted);
    }

    if confirmed.oid == pending.to_oid {
        finish_source_landing(shared, &pending.to_oid, &confirmed)?;
        publish_recovered_canonical_generation(shared, &pending.to_oid)?;
        return Ok(LandingProgress::Progressed);
    }
    if pending.from_oid == pending.to_oid {
        match is_ancestor(
            &shared.paths.repository_root,
            &pending.to_oid,
            &confirmed.oid,
        ) {
            Ok(true) => {
                finish_source_landing(shared, &pending.to_oid, &confirmed)?;
                return Ok(LandingProgress::Progressed);
            }
            Ok(false) => {}
            Err(error) => {
                wait_for_retryable_operation(
                    shared,
                    RetryableOperationKind::InspectCanonical,
                    None,
                    &pending.to_oid,
                    &format!(
                        "canonical ancestry could not be checked while settling legacy publication state: {error:#}"
                    ),
                )?;
                return Ok(LandingProgress::Halted);
            }
        }
    }
    if confirmed.oid == pending.from_oid {
        let phase_changed = {
            let mut state = shared.lock_state()?;
            if state.persistent.pending_landing.as_ref() != Some(&pending) {
                bail!("durable landing identity changed during source recovery");
            }
            state.persistent.pending_landing = None;
            synchronize_publication_mirror(&mut state.persistent);
            shared.set_phase_locked(
                &mut state,
                ManagerPhase::ReadyToLand {
                    integration_oid: pending.to_oid.clone(),
                },
            )?
        };
        if phase_changed {
            shared.changed.notify_all();
        }
        shared.record_event(ManagerEventKind::Waiting {
            reason: format!(
                "interrupted fast-forward made no source change; landing {} will retry automatically",
                pending.to_oid
            ),
        })?;
        return Ok(LandingProgress::Progressed);
    }

    shared.block(
        format!(
            "canonical source moved outside interrupted landing endpoints {} and {}; observed {}",
            pending.from_oid, pending.to_oid, confirmed.oid
        ),
        "inspect the canonical checkout and exact landing endpoints before explicitly resuming",
    )?;
    Ok(LandingProgress::Halted)
}

pub(super) fn finish_source_landing(
    shared: &Shared,
    landing_oid: &str,
    observation: &CanonicalObservation,
) -> Result<()> {
    let settling_legacy_publication = {
        let state = shared.lock_state()?;
        let landing = state
            .persistent
            .pending_landing
            .as_ref()
            .ok_or_else(|| anyhow!("source landing completion has no durable intent"))?;
        if landing.to_oid != landing_oid
            || state.persistent.integration.oid.as_deref() != Some(landing_oid)
        {
            bail!("durable source landing identity changed before completion");
        }
        landing.from_oid == landing.to_oid
    };
    let (proposal_changed, phase_changed) = {
        let mut state = shared.lock_state()?;
        let landing = state
            .persistent
            .pending_landing
            .as_ref()
            .ok_or_else(|| anyhow!("source landing completion has no durable intent"))?;
        if landing.to_oid != landing_oid
            || state.persistent.integration.oid.as_deref() != Some(landing_oid)
        {
            bail!("durable source landing identity changed before completion");
        }
        state.persistent.pending_landing = None;
        state.persistent.integration.prepared_candidate_id = None;
        synchronize_publication_mirror(&mut state.persistent);
        state.persistent.stable_repair_authorization = None;
        state.persistent.canonical.observed_oid = Some(observation.oid.clone());
        state.persistent.canonical.integration_base_oid = Some(landing_oid.to_owned());
        state.persistent.canonical.clean = observation.clean;
        state.persistent.canonical.observed_unix_ms = Some(unix_millis());

        let mut retired_repair_operations = Vec::new();
        if settling_legacy_publication {
            for repair in &mut state.persistent.repairs {
                if repair.operation == GitOperationKind::ValidationFailure
                    && repair.before_oid == landing_oid
                    && repair.status != RepairStatus::Superseded
                {
                    repair.status = RepairStatus::Superseded;
                    retired_repair_operations.push(repair.operation_id.clone());
                }
            }
        }
        let mut changed = Vec::new();
        let awaiting = repositories_awaiting_landing(&state.persistent);
        for proposal in &mut state.persistent.proposals {
            if awaits_repository_landing(proposal, &awaiting) {
                continue;
            }
            let belonged_to_retired_repair = match &proposal.status {
                ProposalStatus::AwaitingConflictRepair { operation_id }
                | ProposalStatus::AwaitingRepairApproval { operation_id, .. } => {
                    retired_repair_operations.contains(operation_id)
                }
                _ => false,
            };
            if matches!(proposal.status, ProposalStatus::Integrated { .. })
                || belonged_to_retired_repair
            {
                proposal.status = ProposalStatus::Landed {
                    canonical_oid: observation.oid.clone(),
                };
                changed.push(proposal.proposal_id.clone());
            }
        }
        let phase_changed = shared.set_phase_locked(&mut state, ManagerPhase::Idle)?;
        let _ = clear_dependency_approval_locked(shared, &mut state)?;
        let proposal_changed = !changed.is_empty();
        for proposal_id in changed {
            shared.record_event_locked(
                &mut state,
                ManagerEventKind::ProposalStatusChanged {
                    proposal_id,
                    status: ProposalStatus::Landed {
                        canonical_oid: observation.oid.clone(),
                    },
                },
            )?;
        }
        (proposal_changed, phase_changed)
    };
    if phase_changed || proposal_changed {
        shared.changed.notify_all();
    }
    shared.record_event(ManagerEventKind::Landed {
        oid: landing_oid.to_owned(),
    })?;
    Ok(())
}

/// The account-side build-v1 receipt of scripts/maintenance_controller.py.
/// This copy grants no privileged authority: root's existing account bridge
/// transfer still verifies and detaches the bytes, and runs them only as account.
pub(super) fn retain_setup_controller(
    source_root: &Path,
    canonical_root: &Path,
    oid: &str,
) -> Result<()> {
    #[derive(Deserialize)]
    struct Receipt {
        schema: u32,
        build_id: String,
        arguments: Vec<String>,
        sha256: String,
    }
    const DIRECTORY: &str = "target/maintenance-controller";
    const RECEIPT: &str = "build-v1.json";
    let source = source_root.join(DIRECTORY);
    let read = |path: &Path, limit: u64| -> Result<Vec<u8>> {
        #[allow(clippy::disallowed_methods)]
        // host-open: opens with O_NONBLOCK and checks the descriptor, so it never waits
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(path)?;
        let before = file.metadata()?;
        ensure!(
            before.is_file() && before.len() <= limit,
            "invalid bounded setup artifact"
        );
        let mut bytes = Vec::new();
        (&file).take(limit + 1).read_to_end(&mut bytes)?;
        let after = file.metadata()?;
        ensure!(
            bytes.len() as u64 == before.len()
                && (
                    before.len(),
                    before.mtime(),
                    before.mtime_nsec(),
                    before.ctime(),
                    before.ctime_nsec()
                ) == (
                    after.len(),
                    after.mtime(),
                    after.mtime_nsec(),
                    after.ctime(),
                    after.ctime_nsec()
                ),
            "setup artifact changed while copying"
        );
        Ok(bytes)
    };
    let receipt_bytes = read(&source.join(RECEIPT), 4096)?;
    let receipt: Receipt = serde_json::from_slice(&receipt_bytes)?;
    ensure!(
        receipt.schema == 1
            && receipt.build_id == oid
            && receipt.arguments
                == [
                    "build",
                    "--release",
                    "--locked",
                    "--no-default-features",
                    "--bin",
                    "seeddeskctl"
                ],
        "setup receipt names another commit or recipe"
    );
    let bytes = read(&source.join("seeddeskctl"), 128 * 1024 * 1024)?;
    ensure!(
        seeddesk_core::digest::hex(Sha256::digest(&bytes)) == receipt.sha256,
        "setup controller digest differs from its receipt"
    );
    let destination = canonical_root.join(DIRECTORY);
    fs::create_dir_all(&destination)?;
    for (name, bytes, mode) in [
        ("seeddeskctl", bytes, 0o555),
        (RECEIPT, receipt_bytes, 0o600),
    ] {
        let mut replacing = seeddesk_atomic_file::Replacing::create(destination.join(name))?;
        replacing.write_all(&bytes)?;
        if name == "seeddeskctl" {
            #[allow(clippy::disallowed_methods)]
            // host-open: reopens the file this function just staged in canonical's target folder, which no sandbox can write, and compares its inode
            let staged = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(replacing.staged_path())?;
            ensure!(
                staged.metadata()?.ino() == replacing.file().metadata()?.ino()
                    && seeddesk_core::build_identity::stamped_build_id_of(&staged)?.as_deref()
                        == Some(oid),
                "setup controller build identity differs from its receipt"
            );
        }
        replacing.commit_with_permissions(fs::Permissions::from_mode(mode))?;
    }
    Ok(())
}

pub(super) fn land_if_ready(
    shared: &Shared,
    old_observation: &CanonicalObservation,
) -> Result<LandingProgress> {
    let (checkpoint, repositories_ready) = {
        let state = shared.lock_state()?;
        (
            validated_integration_checkpoint(&state.persistent)?,
            repository_landing_ready(&state.persistent),
        )
    };
    // The running Merge Manager judges young releases and not-established
    // crates before any repository or SeedDesk branch fast-forwards.
    match ensure_dependencies_approved_for_landing(
        shared,
        checkpoint.as_ref(),
        repositories_ready,
        &old_observation.oid,
    )? {
        LandingProgress::NotNeeded => {}
        progress => return Ok(progress),
    }
    // Land asset repositories before SeedDesk so canonical never references unlanded repo commits.
    if repositories_ready {
        let seeddesk_oid = checkpoint
            .as_ref()
            .map_or(old_observation.oid.as_str(), |(_, integration_oid)| {
                integration_oid.as_str()
            });
        match land_repositories(shared, seeddesk_oid)? {
            LandingProgress::NotNeeded => {}
            progress => return Ok(progress),
        }
    }
    // Recovery can arrive after the final repository intent was settled, so
    // completion is checked even when there is no repository left to land.
    if checkpoint.is_none() && finish_repository_landing(shared, &old_observation.oid)? {
        return Ok(LandingProgress::Progressed);
    }
    let Some((base_oid, integration_oid)) = checkpoint else {
        // Finishing repository work changed its branches even when there
        // was no integrated proposal to complete, such as remote work.
        return Ok(if repositories_ready {
            LandingProgress::Progressed
        } else {
            LandingProgress::NotNeeded
        });
    };
    let clean = match worktree_is_clean(&shared.paths.scratch_worktree) {
        Ok(clean) => clean,
        Err(error) => {
            wait_for_retryable_operation(
                shared,
                RetryableOperationKind::InspectCanonical,
                None,
                &integration_oid,
                &format!("validated integration cleanliness could not be inspected: {error:#}"),
            )?;
            return Ok(LandingProgress::Halted);
        }
    };
    if !clean {
        shared.block(
            format!(
                "validated integration worktree at {integration_oid} contains modified, staged, or untracked files"
            ),
            format!(
                "inspect the manager worktree at {} before explicitly resuming",
                shared.paths.scratch_worktree.display()
            ),
        )?;
        return Ok(LandingProgress::Halted);
    }
    let classified_landing = match batch_allowance(shared).and_then(|allowance| {
        require_range_within_class(
            &shared.paths.repository_root,
            &base_oid,
            &integration_oid,
            "validated landing candidate",
            allowance,
        )
    }) {
        Ok(classified) => classified,
        Err(error) if error.is::<ClassRefusal>() => {
            shared.block(
                format!("{error:#}"),
                "the validated batch crossed the stable boundary and requires manual inspection",
            )?;
            return Ok(LandingProgress::Halted);
        }
        Err(error) => {
            wait_for_retryable_operation(
                shared,
                RetryableOperationKind::InspectCanonical,
                None,
                &integration_oid,
                &format!("validated path classification could not run: {error:#}"),
            )?;
            return Ok(LandingProgress::Halted);
        }
    };
    // Root code reaches canonical, and the next `sudo make run-fast`, only
    // through somebody's press or the person's own setting.
    match root_code_no_press_covered(shared, &base_oid, &integration_oid) {
        Ok(None) => {}
        Ok(Some(root)) => {
            shared.block(
                format!(
                    "the validated batch {integration_oid} changed {} that no approval covered",
                    root_code_hold_description(&root)
                ),
                format!(
                    "read those changes in the manager worktree at {}. Withdraw the work that brought them, or, to let them land, switch off Never merge code that runs as root automatically in the Mutator's Settings → General and resume",
                    shared.paths.scratch_worktree.display()
                ),
            )?;
            return Ok(LandingProgress::Halted);
        }
        Err(error) => {
            wait_for_retryable_operation(
                shared,
                RetryableOperationKind::InspectCanonical,
                None,
                &integration_oid,
                &format!("validated root code classification could not run: {error:#}"),
            )?;
            return Ok(LandingProgress::Halted);
        }
    }
    // Validation and landing query `classify_preview` independently: bundle gates hand over all
    // release binaries, registry previews compose only app payloads/catalog over the exact retained
    // canonical base (never ignored target output), and docs reuse canonical runtime.
    let landing_selection = match repository_apps::classify_preview(
        &shared.paths.scratch_worktree,
        &classified_landing.changed_paths,
    )
    .and_then(|preview| {
        preview
            .unless_standing_programs_change(classified_landing.class.is_stable())
            .gate_selection()
    }) {
        Ok(selection) => selection,
        Err(error) => {
            wait_for_retryable_operation(
                shared,
                RetryableOperationKind::InspectCanonical,
                None,
                &integration_oid,
                &format!("validated landing preview could not be classified: {error:#}"),
            )?;
            return Ok(LandingProgress::Halted);
        }
    };

    let Some(observation) = inspect_canonical_for_retry(
        shared,
        RetryableOperationKind::InspectCanonical,
        &integration_oid,
    )?
    else {
        return Ok(LandingProgress::Halted);
    };
    if observation.branch != old_observation.branch || observation.oid != base_oid {
        shared.record_event(ManagerEventKind::Waiting {
            reason: "canonical checkout advanced after integration validation; resynchronizing"
                .to_owned(),
        })?;
        return Ok(LandingProgress::Progressed);
    }
    if !observation.clean {
        shared.wait_in_phase_once(
            ManagerPhase::WaitingForCleanCheckout {
                integration_oid: integration_oid.clone(),
            },
            format!(
                "canonical checkout is dirty; automatic landing is paused: {}",
                observation
                    .dirty_detail
                    .as_deref()
                    .unwrap_or("cleanliness check found an unspecified input")
            ),
        )?;
        return Ok(LandingProgress::Halted);
    }
    let fast_forward = match is_ancestor(&shared.paths.repository_root, &base_oid, &integration_oid)
    {
        Ok(fast_forward) => fast_forward,
        Err(error) => {
            wait_for_retryable_operation(
                shared,
                RetryableOperationKind::InspectCanonical,
                None,
                &integration_oid,
                &format!("validated fast-forward relationship could not be inspected: {error:#}"),
            )?;
            return Ok(LandingProgress::Halted);
        }
    };
    if !fast_forward {
        shared.block(
            "validated integration commit is not a fast-forward of the canonical base",
            "inspect the recorded integration base and exact validated commit before resuming",
        )?;
        return Ok(LandingProgress::Halted);
    }

    shared.set_phase(ManagerPhase::ReadyToLand {
        integration_oid: integration_oid.clone(),
    })?;
    let purpose = CrossProcessLockPurpose::CanonicalLanding;
    let canonical_guard = match try_lock_canonical_operation(shared, purpose) {
        Ok(guard) => guard,
        Err(error) => {
            wait_for_retryable_operation(
                shared,
                RetryableOperationKind::SynchronizeCanonical,
                None,
                &integration_oid,
                &format!("canonical-operation lock could not be acquired: {error:#}"),
            )?;
            return Ok(LandingProgress::Halted);
        }
    };
    let Some(_canonical_guard) = canonical_guard else {
        shared.record_event(ManagerEventKind::Waiting {
            reason: bounded(&format!(
                "another canonical build or landing holds the canonical-operation lock; {}",
                canonical_operation_contention_detail(shared, purpose)
            )),
        })?;
        return Ok(LandingProgress::Halted);
    };
    // Recheck under the cross-process canonical-operation lock just before mutating the user's
    // checkout so a canonical build and Git fast-forward never observe each other mid-operation;
    // bundle preparation and activation are deliberately excluded.
    let Some(final_observation) = inspect_canonical_for_retry(
        shared,
        RetryableOperationKind::InspectCanonical,
        &integration_oid,
    )?
    else {
        return Ok(LandingProgress::Halted);
    };
    if final_observation.branch != observation.branch
        || final_observation.oid != observation.oid
        || !final_observation.clean
    {
        return Ok(LandingProgress::Progressed);
    }
    let release = shared.paths.scratch_worktree.join("target/release");
    // Every gated landing (including app-only) retains the complete runtime from
    // `PreviewScope::landing_hand_over` with one commit identity; mixed-build output (e.g., from an
    // older manager) is refused to force re-gating, and the commit's own gate—never a list compiled
    // here—defines the executable set.
    let retained = match &landing_selection {
        GateSelection::NoGate => retain_unchanged_canonical_build(
            &shared.paths.git_common_directory,
            &base_oid,
            &integration_oid,
        ),
        GateSelection::Gate(landing_scope) => retain_canonical_build(
            &shared.paths.git_common_directory,
            &release,
            &integration_oid,
            landing_scope,
        ),
    };
    match retained {
        Ok(proof) => {
            // Drop read lease before prune_canonical_builds takes the exclusive lock.
            drop(proof);
        }
        Err(error) => {
            invalidate_validation_for_artifact_rebuild(
                shared,
                &integration_oid,
                &format!(
                    "validated runtime output could not be retained for canonical inheritance: {error:#}"
                ),
            )?;
            return Ok(LandingProgress::Progressed);
        }
    }
    // Prepare the account cache under the canonical-operation lock before write-ahead intent and
    // fast-forward (setup cannot select it until the op ends, and interrupted landings already have
    // it); failure falls back to explicit setup compilation.
    if shared
        .paths
        .scratch_worktree
        .join("target/maintenance-controller/build-v1.json")
        .exists()
    {
        if let Err(error) = retain_setup_controller(
            &shared.paths.scratch_worktree,
            &shared.paths.repository_root,
            &integration_oid,
        ) {
            shared.record_event(ManagerEventKind::Diagnostic {
                message: bounded(&format!(
                    "setup controller for {integration_oid} could not be kept ahead of sudo setup: {error:#}; explicit setup will build it if needed"
                )),
            })?;
        }
    }
    let landing_phase_changed = {
        let mut state = shared.lock_state()?;
        if !shared.admit_transaction_locked(&mut state)? {
            drop(state);
            shared.changed.notify_all();
            return Ok(LandingProgress::Halted);
        }
        if state.persistent.pending_landing.is_some() {
            bail!("another durable canonical landing is already pending");
        }
        state.persistent.pending_landing = Some(PendingLanding {
            from_oid: base_oid.clone(),
            to_oid: integration_oid.clone(),
            // Always empty: the state shape still names them.
            expected_candidate_id: String::new(),
            observed_build_oid: String::new(),
        });
        state.persistent.integration.pending_publication_oid = None;
        state.persistent.integration.prepared_candidate_id = None;
        state.persistent.integration.expected_canonical_candidate_id = None;
        shared.set_phase_locked(
            &mut state,
            ManagerPhase::Landing {
                expected_canonical_oid: base_oid.clone(),
                integration_oid: integration_oid.clone(),
            },
        )?
    };
    if landing_phase_changed {
        shared.changed.notify_all();
    }
    let _git_guard = shared
        .git_operation
        .lock()
        .map_err(|_| anyhow!("merge-manager Git lock was poisoned"))?;
    let output = run_git(
        &shared.paths.repository_root,
        ["merge", "--ff-only", &integration_oid],
    )?;
    if !output.status.success() {
        return handle_failed_landing(shared, &base_oid, &integration_oid, &output);
    }
    let landed = inspect_canonical(&shared.paths.repository_root)?;
    if landed.branch != final_observation.branch || landed.oid != integration_oid || !landed.clean {
        bail!(
            "Git reported a successful fast-forward but canonical state is branch {} at {} (clean={}, detail={:?}), expected clean branch {} at {}",
            landed.branch,
            landed.oid,
            landed.clean,
            landed.dirty_detail,
            final_observation.branch,
            integration_oid
        );
    }
    let scratch_after = git_stdout(&shared.paths.scratch_worktree, ["rev-parse", "HEAD"])?;
    if scratch_after != integration_oid || !worktree_is_clean(&shared.paths.scratch_worktree)? {
        bail!(
            "integration worktree changed after landing; observed HEAD {scratch_after}, expected clean {integration_oid}"
        );
    }
    finish_source_landing(shared, &integration_oid, &landed)?;
    // Source and proposal records have landed; still under the canonical-operation lock, stage the
    // retained runtime via its controller for Super+W—no durable state depends on its outcome.
    publish_landed_canonical_generation(shared, &integration_oid)?;
    if let Err(error) = prune_canonical_builds(&shared.paths.git_common_directory, &integration_oid)
    {
        shared.record_event(ManagerEventKind::Diagnostic {
            message: bounded(&format!(
                "landed {integration_oid}, but superseded canonical build proofs could not be pruned: {error:#}"
            )),
        })?;
    }
    Ok(LandingProgress::Progressed)
}

/// Whether the validated integration holds asset repository work validated together with SeedDesk's
/// exact integration commit; later queued proposals are deliberately excluded since they have not
/// advanced that gated commit.
pub(super) fn repository_landing_ready(state: &PersistentState) -> bool {
    let (work, validated) = validated_repository_work(state);
    work && validated && state.integration.validated_oid == state.integration.oid
}

pub(super) fn validated_integration_checkpoint(
    state: &PersistentState,
) -> Result<Option<(String, String)>> {
    let base_oid = state
        .canonical
        .integration_base_oid
        .clone()
        .ok_or_else(|| anyhow!("integration base is missing"))?;
    let integration_oid = state
        .integration
        .oid
        .clone()
        .ok_or_else(|| anyhow!("integration OID is missing"))?;
    let has_integrated = state
        .proposals
        .iter()
        .any(|proposal| matches!(proposal.status, ProposalStatus::Integrated { .. }));
    let (_, repositories_validated) = validated_repository_work(state);
    Ok((integration_oid != base_oid
        && has_integrated
        && repositories_validated
        && state.integration.validated_oid.as_deref() == Some(integration_oid.as_str()))
    .then_some((base_oid, integration_oid)))
}

pub(super) fn handle_failed_landing(
    shared: &Shared,
    base_oid: &str,
    integration_oid: &str,
    output: &GitOutput,
) -> Result<LandingProgress> {
    handle_failed_landing_with_hook(shared, base_oid, integration_oid, output, || Ok(()))
}

pub(super) fn handle_failed_landing_with_hook<F>(
    shared: &Shared,
    base_oid: &str,
    integration_oid: &str,
    output: &GitOutput,
    before_unchanged_settlement: F,
) -> Result<LandingProgress>
where
    F: FnOnce() -> Result<()>,
{
    let (expected_branch, pending) = {
        let state = shared.lock_state()?;
        (
            state.persistent.canonical.branch.clone().ok_or_else(|| {
                anyhow!("canonical branch disappeared during failed landing recovery")
            })?,
            state
                .persistent
                .pending_landing
                .as_ref()
                .cloned()
                .ok_or_else(|| anyhow!("failed landing lost its durable endpoint intent"))?,
        )
    };
    if pending.from_oid != base_oid || pending.to_oid != integration_oid {
        bail!("failed landing identity changed before endpoint recovery");
    }
    let observation = match inspect_canonical(&shared.paths.repository_root) {
        Ok(observation) => observation,
        Err(error) => {
            wait_for_retryable_operation(
                shared,
                RetryableOperationKind::InspectCanonical,
                None,
                integration_oid,
                &format!("failed landing result could not be proved without guessing: {error:#}"),
            )?;
            return Ok(LandingProgress::Halted);
        }
    };
    let same_branch = observation.branch == expected_branch;
    if same_branch && observation.oid == base_oid {
        before_unchanged_settlement()?;
    }
    let result = reconcile_pending_source_landing(shared, &observation)?;
    let unchanged_intent_was_cleared = same_branch
        && observation.oid == base_oid
        && shared.lock_state()?.persistent.pending_landing.is_none();
    if unchanged_intent_was_cleared {
        shared.record_event(ManagerEventKind::Waiting {
            reason: format!(
                "fast-forward landing made no source change and will retry automatically: {}",
                summarize_git_output(output)
            ),
        })?;
        return Ok(LandingProgress::Halted);
    }
    Ok(result)
}
