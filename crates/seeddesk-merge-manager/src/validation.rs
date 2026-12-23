use super::*;

pub(super) fn validate_if_needed(shared: &Shared) -> Result<ValidationProgress> {
    let (
        base_oid,
        integration_oid,
        validated_oid,
        pending_publication_oid,
        has_integrated,
        repository_integrations,
        (repository_work, repositories_validated),
    ) = {
        let state = shared.lock_state()?;
        (
            state
                .persistent
                .canonical
                .integration_base_oid
                .clone()
                .ok_or_else(|| anyhow!("integration base is missing"))?,
            state
                .persistent
                .integration
                .oid
                .clone()
                .ok_or_else(|| anyhow!("integration OID is missing"))?,
            state.persistent.integration.validated_oid.clone(),
            state.persistent.integration.pending_publication_oid.clone(),
            state
                .persistent
                .proposals
                .iter()
                .any(|proposal| matches!(proposal.status, ProposalStatus::Integrated { .. })),
            state.persistent.integration.repositories.clone(),
            validated_repository_work(&state.persistent),
        )
    };
    let exact_pending_publication =
        pending_publication_oid.as_deref() == Some(integration_oid.as_str());
    let seeddesk_work =
        (integration_oid != base_oid || exact_pending_publication) && has_integrated;
    if !(seeddesk_work || repository_work)
        || (validated_oid.as_deref() == Some(&integration_oid) && repositories_validated)
    {
        return Ok(ValidationProgress::NotNeeded);
    }

    let scratch_head = match git_stdout(&shared.paths.scratch_worktree, ["rev-parse", "HEAD"]) {
        Ok(head) => head,
        Err(error) => {
            wait_for_retryable_operation(
                shared,
                RetryableOperationKind::ValidateCandidate,
                None,
                &integration_oid,
                &format!("integration HEAD could not be inspected before validation: {error:#}"),
            )?;
            return Ok(ValidationProgress::Waiting);
        }
    };
    if scratch_head != integration_oid {
        shared.block(
            format!(
                "refusing to validate mutable scratch HEAD {scratch_head}; expected exact {integration_oid}"
            ),
            format!(
                "inspect the manager worktree at {} before explicitly resuming",
                shared.paths.scratch_worktree.display()
            ),
        )?;
        return Ok(ValidationProgress::Waiting);
    }
    let clean = match worktree_is_clean(&shared.paths.scratch_worktree) {
        Ok(clean) => clean,
        Err(error) => {
            wait_for_retryable_operation(
                shared,
                RetryableOperationKind::ValidateCandidate,
                None,
                &integration_oid,
                &format!(
                    "integration worktree cleanliness could not be inspected before validation: {error:#}"
                ),
            )?;
            return Ok(ValidationProgress::Waiting);
        }
    };
    if !clean {
        shared.block(
            format!(
                "manager integration worktree at exact {integration_oid} contains modified, staged, or untracked files"
            ),
            format!(
                "inspect the manager worktree at {} before explicitly resuming",
                shared.paths.scratch_worktree.display()
            ),
        )?;
        return Ok(ValidationProgress::Waiting);
    }
    let classified = match batch_allowance(shared).and_then(|allowance| {
        require_range_within_class(
            &shared.paths.repository_root,
            &base_oid,
            &integration_oid,
            "combined integration candidate",
            allowance,
        )
    }) {
        Ok(classified) => classified,
        Err(error) if error.is::<ClassRefusal>() => {
            shared.block(
                format!("{error:#}"),
                "the integrated batch crossed the stable boundary and requires manual inspection",
            )?;
            return Ok(ValidationProgress::Waiting);
        }
        Err(error) => {
            wait_for_retryable_operation(
                shared,
                RetryableOperationKind::ValidateCandidate,
                None,
                &integration_oid,
                &format!("integrated path classification could not run: {error:#}"),
            )?;
            return Ok(ValidationProgress::Waiting);
        }
    };
    // Preview scope comes from changed paths and asset repos (`PreviewScope::landing_hand_over`),
    // never chat claims; the gate still provisions VM support and runs every Test Job triggered by
    // changed files (even Markdown-only).
    // Asset repo clones (`app_repositories`) stay held until validation ends, and
    // `changed_repository_apps` are built into the runtime component store so the installer reuses
    // them without recompiling.
    let mut repositories = ValidationRepositories::prepare(&shared.paths, &repository_integrations);
    if let Err(error) = repositories.require_integrations_held(&repository_integrations) {
        wait_for_retryable_operation(
            shared,
            RetryableOperationKind::ValidateCandidate,
            None,
            &integration_oid,
            &format!("the asset repository integrations could not be held for the gate: {error:#}"),
        )?;
        return Ok(ValidationProgress::Waiting);
    }
    let mut changed_paths = classified.changed_paths.clone();
    let mut repository_paths = Vec::new();
    let prepared = integration_changed_paths(shared, &repository_integrations).and_then(|paths| {
        changed_paths.extend(paths.iter().cloned());
        repository_paths = paths;
        prepare_repository_worktrees(shared, &repository_integrations)
    });
    if let Err(error) = prepared {
        wait_for_retryable_operation(
            shared,
            RetryableOperationKind::ValidateCandidate,
            None,
            &integration_oid,
            &format!(
                "the asset repository integrations could not be prepared for the gate: {error:#}"
            ),
        )?;
        return Ok(ValidationProgress::Waiting);
    }
    let hand_over = match classify_validated_preview(shared, &repositories, &changed_paths) {
        Ok(preview) => LandingHandOver {
            preview: preview.unless_standing_programs_change(classified.class.is_stable()),
            repository_apps: changed_repository_apps(shared, &repositories, &repository_paths)?,
        },
        Err(error) => {
            wait_for_retryable_operation(
                shared,
                RetryableOperationKind::ValidateCandidate,
                None,
                &integration_oid,
                &format!("integrated preview could not be classified: {error:#}"),
            )?;
            return Ok(ValidationProgress::Waiting);
        }
    };
    prune_manager_output_logs(shared)?;
    let (attempt, preflight_output_path, started, failures_since_merge) = {
        let mut state = shared.lock_state()?;
        if !shared.admit_transaction_locked(&mut state)? {
            drop(state);
            shared.changed.notify_all();
            return Ok(ValidationProgress::Waiting);
        }
        // A request to stop names one exact run. Anything left over from a
        // run which ended before its request arrived belongs to no attempt
        // this one could be, so it is dropped rather than carried forward.
        state.cancel_validation = None;
        state.persistent.validation_attempt = state.persistent.validation_attempt.saturating_add(1);
        let attempt = state.persistent.validation_attempt;
        let failures_since_merge = state.persistent.validation_failures_since_merge;
        let output_path = shared
            .paths
            .validation_directory
            .join(format!("{integration_oid}-{attempt}-prerequisite.log"));
        let started = unix_millis();
        state.persistent.integration.validation = Some(ValidationRecord {
            oid: integration_oid.clone(),
            attempt,
            started_unix_ms: started,
            completed_unix_ms: None,
            success: None,
            output_path: output_path.clone(),
        });
        let phase_changed = shared.set_phase_locked(
            &mut state,
            ManagerPhase::Validating {
                oid: integration_oid.clone(),
                attempt,
                started_unix_ms: started,
                output_path: output_path.clone(),
                failures_since_merge,
            },
        )?;
        shared.record_event_locked(
            &mut state,
            ManagerEventKind::ValidationStarted {
                oid: integration_oid.clone(),
                attempt,
                output_path: output_path.clone(),
            },
        )?;
        let _ = phase_changed;
        (attempt, output_path, started, failures_since_merge)
    };
    shared.changed.notify_all();
    // Judge young releases and not-established crates early in parallel with
    // the gate so the person can confirm while the gate runs; errors are
    // ignored here and only landing's judgement holds.
    spawn_early_dependency_judgement(
        shared,
        &integration_oid,
        &repository_integrations,
        seeddesk_work,
    );
    if let Err(error) = require_background_work_for_heavy_job("Merge Manager validation") {
        return wait_for_validation_prerequisite(
            shared,
            &integration_oid,
            attempt,
            &preflight_output_path,
            format!("{error:#}"),
        );
    }
    if let Err(error) = repositories.write_host_input(
        &shared
            .paths
            .validation_directory
            .join(format!("{integration_oid}-{attempt}-app-repositories.json")),
    ) {
        return wait_for_validation_prerequisite(
            shared,
            &integration_oid,
            attempt,
            &preflight_output_path,
            format!("the asset repository list could not be written for the gate: {error:#}"),
        );
    }
    for note in repositories.notes() {
        shared.record_event(ManagerEventKind::Diagnostic {
            message: format!("validation {integration_oid} attempt {attempt}: {note}"),
        })?;
    }

    if let Err(error) = prepare_protected_toolchain(shared, &integration_oid, attempt) {
        return wait_for_validation_prerequisite(
            shared,
            &integration_oid,
            attempt,
            &preflight_output_path,
            format!("the protected Rust toolchain is unavailable: {error:#}"),
        );
    }
    if let Err(error) = ensure_shared_vm_cache(shared) {
        return wait_for_validation_prerequisite(
            shared,
            &integration_oid,
            attempt,
            &preflight_output_path,
            format!("shared VM cache is unavailable: {error:#}"),
        );
    }
    let vm_acceptance_lock = match validation_prerequisite_lock(shared) {
        Ok(path) => Some(path),
        Err(error) => {
            return wait_for_validation_prerequisite(
                shared,
                &integration_oid,
                attempt,
                &preflight_output_path,
                format!("validation sandbox is unavailable: {error:#}"),
            )
        }
    };

    {
        let preflight = match run_validation_stage(
            shared,
            vm_acceptance_lock.as_deref(),
            &repositories,
            &base_oid,
            None,
            &shared.validation_command.prerequisite_program,
            &shared.validation_command.prerequisite_arguments,
            &preflight_output_path,
            Some(VALIDATION_PREREQUISITE),
            "validation prerequisite probe",
            &integration_oid,
            attempt,
            None,
        ) {
            Ok(supervised) => supervised,
            Err(error) => {
                return wait_for_validation_prerequisite(
                    shared,
                    &integration_oid,
                    attempt,
                    &preflight_output_path,
                    format!("validation prerequisite probe could not run: {error:#}"),
                )
            }
        };
        if preflight.shutdown {
            return Ok(ValidationProgress::Progressed);
        }
        if preflight.timed_out || !preflight.status.success() {
            return wait_for_validation_prerequisite(
                shared,
                &integration_oid,
                attempt,
                &preflight_output_path,
                if preflight.timed_out {
                    format!(
                        "validation prerequisite probe timed out after {} seconds",
                        VALIDATION_PREREQUISITE_TIMEOUT.as_secs()
                    )
                } else {
                    format!(
                        "validation prerequisite probe exited with {}",
                        preflight.status
                    )
                },
            );
        }
    }

    if let BuildTreePreparation::Discarded(reason) =
        prepare_retained_build_trees(&shared.paths.scratch_worktree)?
    {
        shared.record_event(ManagerEventKind::Diagnostic {
            message: format!("validation {integration_oid} attempt {attempt}: {reason}"),
        })?;
    }
    let output_path = shared
        .paths
        .validation_directory
        .join(format!("{integration_oid}-{attempt}.log"));
    {
        let mut state = shared.lock_state()?;
        let record = state
            .persistent
            .integration
            .validation
            .as_mut()
            .ok_or_else(|| anyhow!("active validation record disappeared"))?;
        if record.oid != integration_oid || record.attempt != attempt {
            bail!("validation record changed after its prerequisite probe");
        }
        record.output_path = output_path.clone();
        shared.persist_locked(&state)?;
    }
    shared.set_phase(ManagerPhase::Validating {
        oid: integration_oid.clone(),
        attempt,
        started_unix_ms: started,
        output_path: output_path.clone(),
        failures_since_merge,
    })?;
    // Repairs are authored here, so this environment runs its own Flake
    // Gate before asking acceptance to start. Imported chat tests remain
    // outside qualification, as the existing repair selector specifies.
    let flake_output = shared
        .paths
        .validation_directory
        .join(format!("{integration_oid}-{attempt}-flake.log"));
    let flake = if shared
        .paths
        .scratch_worktree
        .join("scripts/flake-gate.sh")
        .is_file()
        && !qualification_repairs(shared, &base_oid)?.repairs.is_empty()
    {
        Some(run_validation_stage(
            shared,
            vm_acceptance_lock.as_deref(),
            &repositories,
            &base_oid,
            None,
            Path::new("/usr/bin/make"),
            &["flake-gate".into()],
            &flake_output,
            None,
            "Flake Gate",
            &integration_oid,
            attempt,
            Some(&ValidationRun {
                oid: integration_oid.clone(),
                attempt,
            }),
        ))
    } else {
        None
    };
    let flake_stopped = flake.as_ref().is_some_and(|result| {
        result.as_ref().map_or(true, |result| {
            !result.status.success() || result.cancelled || result.shutdown
        })
    });
    let started = if flake.is_some() && !flake_stopped {
        // Repetitions have their own lifetime. Acceptance's clock and future
        // duration estimates begin only once that prerequisite is satisfied.
        let started = unix_millis();
        {
            let mut state = shared.lock_state()?;
            if let Some(record) = state.persistent.integration.validation.as_mut() {
                record.started_unix_ms = started;
            }
            shared.persist_locked(&state)?;
        }
        shared.set_phase(ManagerPhase::Validating {
            oid: integration_oid.clone(),
            attempt,
            started_unix_ms: started,
            output_path: output_path.clone(),
            failures_since_merge,
        })?;
        started
    } else {
        started
    };
    let result = if flake_stopped {
        flake.expect("a stopped Flake Gate has a result")
    } else {
        run_validation_stage(
            shared,
            vm_acceptance_lock.as_deref(),
            &repositories,
            &base_oid,
            Some(&hand_over),
            &shared.validation_command.program,
            &shared.validation_command.arguments,
            &output_path,
            None,
            "validation gate",
            &integration_oid,
            attempt,
            Some(&ValidationRun {
                oid: integration_oid.clone(),
                attempt,
            }),
        )
    };
    let output_path = if flake_stopped {
        flake_output
    } else {
        output_path
    };
    {
        let mut state = shared.lock_state()?;
        if let Some(record) = state.persistent.integration.validation.as_mut() {
            record.output_path = output_path.clone();
        }
        shared.persist_locked(&state)?;
    }
    let mut supervised = match result {
        Ok(supervised) => supervised,
        Err(error) => {
            if !flake_stopped && !seeddesk_workflow::gate_checkpoint::is_storage_error(&error) {
                record_check_history(
                    shared,
                    &integration_oid,
                    attempt,
                    &base_oid,
                    started,
                    seeddesk_workflow::check_history::Verdict::Error,
                );
            }
            return wait_for_validation_prerequisite(
                shared,
                &integration_oid,
                attempt,
                &output_path,
                format!("validation gate could not run: {error:#}"),
            );
        }
    };
    let status = supervised.status;
    let gate_exit = classify_validation_gate_exit(status.success());
    // Run locally (not remotely) so the built recipe bytes stay local for landing to copy.
    if status.success()
        && !supervised.cancelled
        && !supervised.shutdown
        && shared
            .paths
            .scratch_worktree
            .join("scripts/maintenance_controller.py")
            .is_file()
    {
        let setup_output = shared
            .paths
            .validation_directory
            .join(format!("{integration_oid}-{attempt}-setup-controller.log"));
        let prepared = run_validation_stage(
            shared,
            vm_acceptance_lock.as_deref(),
            &repositories,
            &base_oid,
            None,
            Path::new("/usr/bin/python3"),
            &[
                "-B".into(),
                "scripts/maintenance_controller.py".into(),
                "--root".into(),
                ".".into(),
                "prepare".into(),
            ],
            &setup_output,
            None,
            "setup controller preparation",
            &integration_oid,
            attempt,
            Some(&ValidationRun {
                oid: integration_oid.clone(),
                attempt,
            }),
        );
        let failure = match prepared {
            Ok(result) => {
                supervised.cancelled |= result.cancelled;
                supervised.shutdown |= result.shutdown;
                (!result.status.success() || result.cancelled || result.shutdown)
                    .then(|| format!("preparation exited with {}", result.status))
            }
            Err(error) => Some(format!("{error:#}")),
        };
        if let Some(failure) = failure {
            shared.record_event(ManagerEventKind::Diagnostic {
                message: bounded(&format!(
                    "setup controller preparation did not finish; explicit sudo setup retains its build fallback; details in {}: {failure}",
                    setup_output.display()
                )),
            })?;
        }
    }
    let head_after = git_stdout(&shared.paths.scratch_worktree, ["rev-parse", "HEAD"])?;
    let exact = head_after == integration_oid;
    let clean_after = worktree_is_clean(&shared.paths.scratch_worktree)?
        && repository_worktrees_unchanged(&repository_integrations)?;
    let success =
        !supervised.cancelled && gate_exit == ValidationGateExit::Success && exact && clean_after;
    {
        let mut state = shared.lock_state()?;
        let record = state
            .persistent
            .integration
            .validation
            .as_mut()
            .ok_or_else(|| anyhow!("active validation record disappeared"))?;
        if record.oid != integration_oid || record.attempt != attempt {
            bail!("validation record changed while its command was running");
        }
        record.output_path = output_path.clone();
        record.completed_unix_ms = Some(unix_millis());
        // Keep cancelled runs as None; Some(false) is reserved for gate rejections and triggers
        // repair.
        record.success = if supervised.cancelled {
            None
        } else {
            Some(success)
        };
        if success {
            state.persistent.integration.validated_oid = Some(integration_oid.clone());
            mark_repositories_validated(&mut state.persistent, &repository_integrations);
        }
        // This run is over however it ended, so a request to stop it means
        // nothing from here on — including one that arrived too late to be
        // acted on, or one whose run ended in a way the stop path never sees.
        state.cancel_validation = None;
        shared.persist_locked(&state)?;
    }
    // Gate sandbox hides SDScheduler's admin socket, so the host records accepted pairs afterward.
    if success {
        if let Some(admin_socket) = seeddesk_workflow::sdscheduler_ipc::existing_admin_socket(
            &shared.paths.shared_state_directory,
        ) {
            for pair in repositories.confirmed_pairs(
                &shared.paths.scratch_worktree,
                &live_gate::manager_attempt(&integration_oid, attempt),
                &integration_oid,
                &repository_integrations,
            ) {
                if let Err(error) = seeddesk_workflow::sdscheduler_ipc::accept_repository(
                    &admin_socket,
                    &integration_oid,
                    &pair.name,
                    &pair.commit,
                    &pair.apps,
                    seeddesk_workflow::sdscheduler_ipc::DEFAULT_TIMEOUT,
                ) {
                    eprintln!(
                        "merge-manager could not record accepted repository {}: {error:#}",
                        pair.name
                    );
                }
            }
        }
    }
    if !flake_stopped {
        record_check_history(
            shared,
            &integration_oid,
            attempt,
            &base_oid,
            started,
            if supervised.cancelled {
                seeddesk_workflow::check_history::Verdict::Cancelled
            } else if supervised.shutdown {
                seeddesk_workflow::check_history::Verdict::Interrupted
            } else if success {
                seeddesk_workflow::check_history::Verdict::Passed
            } else {
                seeddesk_workflow::check_history::Verdict::Failed
            },
        );
    }
    if supervised.shutdown {
        return Ok(ValidationProgress::Progressed);
    }

    if !exact {
        record_validation_finished(shared, &integration_oid, false, &output_path)?;
        shared.block(
            format!(
                "integration HEAD moved from {integration_oid} to {head_after} during validation"
            ),
            "inspect the manager worktree and validation log; never approve a result whose exact commit changed",
        )?;
    } else if !clean_after {
        record_validation_finished(shared, &integration_oid, false, &output_path)?;
        shared.block(
            format!(
                "validation left exact integration commit {integration_oid} with tracked or untracked changes"
            ),
            "inspect the validation log and manager worktree; dirty validation output cannot be landed",
        )?;
    } else if supervised.cancelled {
        // The exact commit and clean worktree above are what the queued
        // proposals are about to merge into, so they are established before a
        // stop is treated as the ordinary thing it is.
        finish_stopped_validation(shared, &integration_oid, attempt, &output_path)?;
        let pending_decline = {
            let mut state = shared.lock_state()?;
            if state.pending_dependency_decline.as_deref() == Some(integration_oid.as_str()) {
                state.pending_dependency_decline = None;
                state
                    .dependency_approval
                    .clone()
                    .filter(|question| question.commit_oid == integration_oid)
            } else {
                None
            }
        };
        if let Some(question) = pending_decline {
            let mut state = shared.lock_state()?;
            register_declined_dependency_landing_locked(shared, &mut state, question)?;
            drop(state);
            shared.changed.notify_all();
        }
    } else if gate_exit == ValidationGateExit::Failure {
        let postflight_output_path = shared.paths.validation_directory.join(format!(
            "{integration_oid}-{attempt}-postfailure-prerequisite.log"
        ));
        let postflight = run_validation_stage(
            shared,
            vm_acceptance_lock.as_deref(),
            &repositories,
            &base_oid,
            None,
            &shared.validation_command.prerequisite_program,
            &shared.validation_command.prerequisite_arguments,
            &postflight_output_path,
            Some(VALIDATION_PREREQUISITE),
            "postfailure validation prerequisite probe",
            &integration_oid,
            attempt,
            None,
        );
        // Gate output is candidate-controlled; only the separate postflight probe classifies
        // outages.
        match postflight {
            Ok(result) if !result.timed_out && result.status.success() => {
                finish_genuine_validation_failure(shared, &integration_oid, &output_path)?;
            }
            Ok(result) => {
                return wait_for_validation_prerequisite(
                    shared,
                    &integration_oid,
                    attempt,
                    &postflight_output_path,
                    if result.timed_out {
                        "postfailure validation prerequisite probe timed out".to_owned()
                    } else {
                        format!(
                            "validation prerequisites became unavailable while the gate ran ({})",
                            result.status
                        )
                    },
                )
            }
            Err(error) => {
                return wait_for_validation_prerequisite(
                    shared,
                    &integration_oid,
                    attempt,
                    &postflight_output_path,
                    format!("postfailure prerequisite probe could not run: {error:#}"),
                )
            }
        }
    } else {
        record_validation_finished(shared, &integration_oid, true, &output_path)?;
        let _ = supersede_pending_validation_repair(
            shared,
            &integration_oid,
            None,
            ValidationRepairSupersession::PreserveOutcome,
        )?;
    }
    Ok(ValidationProgress::Progressed)
}

/// Settle a person-stopped run and return to Idle without recording a candidate verdict so the
/// commit still requires gating.
/// Returning to Idle restarts the reconciler at queue-merge before re-testing (or re-gates the same
/// commit if nothing is queued).
pub(super) fn finish_stopped_validation(
    shared: &Shared,
    integration_oid: &str,
    attempt: u32,
    output_path: &Path,
) -> Result<()> {
    append_diagnostic_log(
        output_path,
        "stopped at a person's request so it starts over after anything queued merges; this run reached no verdict about the candidate",
    )?;
    {
        let mut state = shared.lock_state()?;
        shared.record_event_locked(
            &mut state,
            ManagerEventKind::ValidationCancelled {
                oid: integration_oid.to_owned(),
                attempt,
                output_path: output_path.to_path_buf(),
            },
        )?;
        let _ = shared.set_phase_locked(&mut state, ManagerPhase::Idle)?;
    }
    shared.changed.notify_all();
    Ok(())
}

pub(super) fn finish_genuine_validation_failure(
    shared: &Shared,
    integration_oid: &str,
    output_path: &Path,
) -> Result<()> {
    record_validation_finished(shared, integration_oid, false, output_path)?;
    // Only genuine candidate rejections increment `validation_failures_since_merge`; stops,
    // prerequisite outages, and aborted gates are excluded so machine issues aren't miscounted as
    // bad changes.
    {
        let mut state = shared.lock_state()?;
        state.persistent.validation_failures_since_merge = state
            .persistent
            .validation_failures_since_merge
            .saturating_add(1);
        shared.persist_locked(&state)?;
    }
    let pending_publication = shared
        .lock_state()?
        .persistent
        .integration
        .pending_publication_oid
        .as_deref()
        == Some(integration_oid);
    if pending_publication {
        // Source may advance during gate; defer LLM repair until pending-publication recovery
        // rechecks canonical source under lock.
        shared.set_phase(ManagerPhase::Idle)?;
        shared.record_event(ManagerEventKind::Waiting {
            reason: format!(
                "validation failed for pending publication {integration_oid}; canonical source identity will be rechecked before automatic repair"
            ),
        })?;
    } else {
        register_validation_failure(shared, integration_oid)?;
    }
    Ok(())
}

/// Append the ended gate's summary to repository check history once the sandbox exits (the sandbox
/// hides manager state).
/// Observation-only: no decision reads this history, and write failures only log a single line.
fn record_check_history(
    shared: &Shared,
    integration_oid: &str,
    attempt: u32,
    base_oid: &str,
    started_unix_ms: u64,
    verdict: seeddesk_workflow::check_history::Verdict,
) {
    let identity = live_gate::manager_attempt(integration_oid, attempt);
    if let Err(error) = seeddesk_workflow::check_history::record(
        &shared.paths.scratch_worktree,
        &shared.paths.shared_state_directory,
        &seeddesk_workflow::check_history::Run {
            source: seeddesk_workflow::check_history::Source::MergeManager,
            attempt: &identity,
            commit: integration_oid,
            base: Some(base_oid),
            started_unix_ms,
            ended_unix_ms: unix_millis(),
            verdict,
        },
    ) {
        eprintln!("merge-manager could not record which checks its gate ran: {error:#}");
    }
}

pub(super) fn classify_validation_gate_exit(status_success: bool) -> ValidationGateExit {
    if status_success {
        ValidationGateExit::Success
    } else {
        ValidationGateExit::Failure
    }
}

pub(super) fn record_validation_finished(
    shared: &Shared,
    oid: &str,
    success: bool,
    output_path: &Path,
) -> Result<()> {
    shared.record_event(ManagerEventKind::ValidationFinished {
        oid: oid.to_owned(),
        success,
        output_path: output_path.to_path_buf(),
    })?;
    Ok(())
}

pub(super) fn validation_prerequisite_lock(shared: &Shared) -> Result<PathBuf> {
    if !Path::new(BWRAP_PATH).is_file() {
        bail!("authoritative validation requires exact {BWRAP_PATH}");
    }
    ensure_vm_acceptance_lock(&shared.paths)
}

/// Run one stage of a candidate's validation as a supervised child.
///
/// `stoppable` is `Some` only for the authoritative gate itself. The
/// prerequisite probes around it decide whether the run means anything at all
/// and take seconds, so stopping them would answer nothing sooner.
/// `hand_over` is `Some` only for the authoritative gate too: what it names is
/// what that gate hands over for the landing.
#[allow(clippy::too_many_arguments)]
pub(super) fn run_validation_stage(
    shared: &Shared,
    vm_acceptance_lock: Option<&Path>,
    repositories: &ValidationRepositories,
    gate_base_oid: &str,
    hand_over: Option<&LandingHandOver>,
    program: &Path,
    arguments: &[OsString],
    output_path: &Path,
    patience: Option<Patience>,
    label: &str,
    oid: &str,
    attempt: u32,
    stoppable: Option<&ValidationRun>,
) -> Result<SupervisedExit> {
    if stoppable.is_some() {
        #[cfg(not(any(test, feature = "harness-clock")))]
        let check_host_storage = seeddesk_workflow::gate_checkpoint::check_host_storage;
        #[cfg(any(test, feature = "harness-clock"))]
        let check_host_storage = shared.check_host_storage;
        check_host_storage(&[&shared.paths.shared_state_directory, output_path])?;
        let mut state = shared.lock_state()?;
        if let Some(record) = state.persistent.integration.validation.as_mut() {
            record.output_path = output_path.to_path_buf();
        }
        shared.persist_locked(&state)?;
    }
    let mut command = configured_validation_command(
        shared,
        vm_acceptance_lock,
        repositories,
        gate_base_oid,
        program,
        arguments,
    )?;
    if let Some(hand_over) = hand_over {
        hand_over.configure(&mut command);
    }
    let activity = shared.begin_activity(
        ActivitySource::Validation {
            oid: oid.to_owned(),
            attempt,
            stage: label.to_owned(),
        },
        output_path,
    )?;
    let stage_attempt_id = if stoppable.is_some() && label == "validation gate" {
        let identity = live_gate::manager_attempt(oid, attempt);
        command.env(live_gate::ATTEMPT_ENV, &identity);
        identity
    } else {
        live_gate::manager_stage_attempt(oid, attempt, label)
    };
    command.env(
        seeddesk_workflow::sdscheduler_ipc::ATTEMPT_ID_ENV,
        &stage_attempt_id,
    );
    command.env(
        live_gate::ATTEMPT_STARTED_ENV,
        seeddesk_core::clock::wall_unix_millis().to_string(),
    );
    let host_unusable = Arc::new(Mutex::new(None));
    let (mut child, log_threads) = spawn_with_observed_log(
        &mut command,
        output_path,
        Some(&activity.child()),
        Some(Arc::clone(&host_unusable)),
    )
    .with_context(|| format!("run {label} {}", program.display()))?;
    let supervised =
        match super::child::wait_for_child_deadline(shared, &mut child, patience, label, stoppable)
        {
            Ok(supervised) => {
                if supervised.cancelled || supervised.shutdown {
                    if let Some(socket) = sdscheduler_service_socket(&shared.paths) {
                        let _ = seeddesk_workflow::sdscheduler_ipc::cancel_matching_requests(
                            &socket,
                            &shared.paths.scratch_worktree,
                            Some(&stage_attempt_id),
                            Duration::from_secs(2),
                        );
                    }
                }
                supervised
            }
            Err(error) => {
                let termination_error = terminate_child_process_group(&mut child, label).err();
                if let Some(socket) = sdscheduler_service_socket(&shared.paths) {
                    let _ = seeddesk_workflow::sdscheduler_ipc::cancel_matching_requests(
                        &socket,
                        &shared.paths.scratch_worktree,
                        Some(&stage_attempt_id),
                        Duration::from_secs(2),
                    );
                }
                let logging_error = join_log_threads(log_threads).err();
                let mut context = format!("supervise {label}");
                if let Some(cleanup_error) = termination_error {
                    context.push_str(&format!(
                        "; terminating it after supervision failed also failed: {cleanup_error:#}"
                    ));
                }
                if let Some(cleanup_error) = logging_error {
                    context.push_str(&format!(
                        "; joining its log writers also failed: {cleanup_error:#}"
                    ));
                }
                return Err(error).context(context);
            }
        };
    join_log_threads(log_threads)?;
    let condition = host_unusable
        .lock()
        .map_err(|_| anyhow!("host condition lock was poisoned"))?
        .clone();
    if !supervised.status.success() {
        if let Some(condition) = condition {
            return Err(io::Error::new(io::ErrorKind::StorageFull, condition).into());
        }
    }
    Ok(supervised)
}

/// The directory below the validation sandbox's private `$HOME` tmpfs that
/// receives a program the sandbox would otherwise hide.
pub(super) const VALIDATION_PROGRAM_DIRECTORY: &str = ".seeddesk-validation-programs";

/// Sandbox masks $HOME and runtime; ro-bind $HOME binaries into writable $HOME tmpfs after masks
/// (controller uses /proc/self/exe).
pub(super) fn bind_validation_program(
    command: &mut Command,
    program: &Path,
    home: &Path,
) -> Result<PathBuf> {
    if !program.is_absolute() || !program.starts_with(home) {
        return Ok(program.to_path_buf());
    }
    let name = program
        .file_name()
        .with_context(|| format!("validation program {} has no file name", program.display()))?;
    let destination = home.join(VALIDATION_PROGRAM_DIRECTORY).join(name);
    command.arg("--ro-bind").arg(program).arg(&destination);
    Ok(destination)
}

pub(super) fn configured_validation_command(
    shared: &Shared,
    vm_acceptance_lock: Option<&Path>,
    repositories: &ValidationRepositories,
    gate_base_oid: &str,
    program: &Path,
    arguments: &[OsString],
) -> Result<Command> {
    require_background_work_for_heavy_job("Merge Manager validation")?;
    if shared.validation_command.unsandboxed {
        let mut command = Command::new(program);
        command
            .args(arguments)
            .current_dir(&shared.paths.scratch_worktree)
            .env("SEEDDESK_GATE_BASE_OID", gate_base_oid);
        repositories.configure_unsandboxed_environment(&mut command);
        return Ok(command);
    }
    let toolchain = selected_toolchain(&shared.paths)?;
    let mut command = seeddesk_core::sandbox::background_namespace_command(Path::new(BWRAP_PATH))
        .context("prepare integration gate background resource control")?;
    let proof_store = ensure_proof_store(&shared.paths)?;
    let tree_check_cache = ensure_tree_check_cache(&shared.paths)?;
    let test_worker_group = delegated_test_worker_group();
    configure_validation_sandbox_filesystem(
        &mut command,
        &shared.paths,
        vm_acceptance_lock,
        &proof_store,
        test_worker_group.as_deref(),
    )?;
    // Shared runtime component store, bound writable so the gate reuses component outputs built by
    // any checkout and saves newly passing outputs for others.
    let component_store = ensure_component_store(&shared.paths)?;
    command
        .arg("--bind")
        .arg(&component_store)
        .arg(&component_store);
    // The configured asset repositories this validation tests, read-only.
    repositories.configure_sandbox(&mut command);
    // The private-term facts, read now as the person: the sandbox's own
    // `$HOME` is empty, so without them the check could not see the owner's
    // list that turns it on.
    let private_terms = hand_private_terms(&mut command, &shared.paths)?;
    let home = PathBuf::from(env::var_os("HOME").context("HOME is required for validation")?);
    let program = bind_validation_program(&mut command, program, &home)?;
    command.env_clear();
    if let Some(facts) = &private_terms {
        command.env(seeddesk_workflow::private_terms::ENVIRONMENT, facts);
    }
    configure_protected_toolchain(&mut command, &toolchain)?;
    command
        .arg("--")
        .arg(&program)
        .args(arguments)
        .current_dir(&shared.paths.scratch_worktree)
        .env("SEEDDESK_PROJECT_ROOT", &shared.paths.scratch_worktree)
        .env("SEEDDESK_MUTATOR_WORKTREE", &shared.paths.scratch_worktree)
        // Scope the authoritative integration gate to exactly what the
        // combined candidate adds over its current canonical base. This is a
        // direct Git comparison, not cached acceptance evidence.
        .env("SEEDDESK_GATE_BASE_OID", gate_base_oid)
        .env(
            QUALIFICATION_REPAIRS_ENV,
            serde_json::to_string(&qualification_repairs(shared, gate_base_oid)?)?,
        )
        .env("SEEDDESK_ISOLATED_VALIDATION", "1")
        .env("SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE", "1")
        .env("SEEDDESK_FLAKE_GATE_PROTOCOL", "1")
        .env(
            "SEEDDESK_CANONICAL_PROJECT_ROOT",
            &shared.paths.repository_root,
        )
        .env(
            "CARGO_TARGET_DIR",
            shared.paths.scratch_worktree.join("target"),
        )
        .env("HOME", &home)
        .env("TMPDIR", "/tmp")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env(GATE_LANDING_ENV, "1")
        .env(seeddesk_workflow::sdscheduler_ipc::QUEUE_ENV, "main")
        .env(
            seeddesk_workflow::sdscheduler_ipc::PRIORITY_ENV,
            seeddesk_workflow::sdscheduler_ipc::format_priority(&[
                seeddesk_workflow::sdscheduler_ipc::APP_TIER_MUTATOR,
                seeddesk_workflow::sdscheduler_ipc::TIER_MERGE_MANAGER,
            ]),
        )
        .env(
            seeddesk_workflow::sdscheduler_ipc::REQUEST_KIND_ENV,
            "merge_manager",
        )
        // Shared state is masked by tmpfs above and re-bound selectively; SHARED_STATE_ENV lets
        // the gate find those binds at their usual paths.
        .env(SHARED_STATE_ENV, &shared.paths.shared_state_directory)
        // The shared proof store, bound read-only above: SDScheduler owns all
        // proof writes on the host, while the tree check keeps its memo cache
        // in the separate non-authoritative `tree-check-cache` directory.
        .env(seeddesk_core::gate_history::PROOF_STORE_ENV, &proof_store)
        .env(
            seeddesk_core::gate_history::TREE_CHECK_CACHE_ENV,
            &tree_check_cache,
        )
        .env(
            seeddesk_core::gate_history::COMPONENT_STORE_ENV,
            &component_store,
        )
        .stdin(Stdio::null())
        .process_group(0);
    repositories.configure_environment(&mut command);
    command.env(
        SDSCHEDULER_SOCKET_ENV,
        seeddesk_workflow::sdscheduler_ipc::repo_socket_path(&shared.paths.shared_state_directory),
    );
    if let Some(group) = &test_worker_group {
        command.env(TEST_WORKER_CGROUP_ENV, group);
    }
    // One merge environment spans all gates (including automatic repairs) until new work joins
    // integration: previously failed jobs run first.
    // Follows chat fail-fast rules: on first failure no new jobs start, while running jobs finish
    // and keep their proofs.
    let environment = {
        let state = shared.lock_state()?;
        seeddesk_core::gate_history::merge_environment(&state.persistent.validation_environment)
    };
    if let Some(environment) = environment {
        command
            .env(
                seeddesk_core::gate_history::GATE_ENVIRONMENT_ENV,
                environment,
            )
            .env(
                seeddesk_core::gate_history::GATE_HISTORY_FILE_ENV,
                ensure_gate_history_record(&shared.paths)?,
            );
    }
    if let Some(vm_acceptance_lock) = vm_acceptance_lock {
        command
            .env(
                VALIDATION_VM_CACHE_ENV,
                shared.paths.scratch_worktree.join("tests/vm/cache"),
            )
            .env(VALIDATION_VM_LOCK_ENV, vm_acceptance_lock)
            .env(VALIDATION_REQUIRE_FREE_VM_SLOT_ENV, "1");
    }
    seeddesk_agent_git::remove_git_environment(&mut command);
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0");
    seeddesk_core::gate_priority::configure_background_work_priority(&mut command)
        .context("set the authoritative integration gate's background priority")?;
    Ok(command)
}

pub(super) fn wait_for_validation_prerequisite(
    shared: &Shared,
    integration_oid: &str,
    attempt: u32,
    output_path: &Path,
    reason: String,
) -> Result<ValidationProgress> {
    append_diagnostic_log(output_path, &reason)?;
    let reason = bounded(&reason);
    {
        let mut state = shared.lock_state()?;
        let record = state
            .persistent
            .integration
            .validation
            .as_mut()
            .ok_or_else(|| anyhow!("active validation record disappeared"))?;
        if record.oid != integration_oid || record.attempt != attempt {
            bail!("validation record changed while recording a prerequisite wait");
        }
        record.completed_unix_ms = Some(unix_millis());
        // The candidate gate did not run (or could not be classified) while a
        // prerequisite was unavailable. Keep this distinct from a genuine
        // candidate failure, which is the only state recorded as `Some(false)`.
        record.success = None;
        let _ = shared.set_phase_locked(
            &mut state,
            ManagerPhase::WaitingForValidationPrerequisite {
                oid: integration_oid.to_owned(),
                reason: reason.clone(),
                output_path: output_path.to_path_buf(),
            },
        )?;
        shared.record_event_locked(
            &mut state,
            ManagerEventKind::ValidationPrerequisiteUnavailable {
                oid: integration_oid.to_owned(),
                reason: reason.clone(),
                output_path: output_path.to_path_buf(),
            },
        )?;
        shared.record_event_locked(
            &mut state,
            ManagerEventKind::Waiting {
                reason: format!(
                    "validation of {integration_oid} is waiting for a prerequisite: {reason}; it will retry automatically"
                ),
            },
        )?;
    }
    shared.changed.notify_all();
    Ok(ValidationProgress::Waiting)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ValidationRepairSupersession {
    PreserveOutcome,
    RetryUnchanged,
}

pub(super) fn supersede_pending_validation_repair(
    shared: &Shared,
    integration_oid: &str,
    expected_operation_id: Option<&str>,
    supersession: ValidationRepairSupersession,
) -> Result<Option<String>> {
    let changed = {
        let mut state = shared.lock_state()?;
        let pending = state.persistent.repairs.iter().position(|repair| {
            repair.operation == GitOperationKind::ValidationFailure
                && repair.status == RepairStatus::AwaitingEdits
                && repair.before_oid == integration_oid
                && repair.resulting_oid.is_none()
                && expected_operation_id
                    .is_none_or(|operation_id| repair.operation_id == operation_id)
        });
        let Some(index) = pending else {
            return Ok(None);
        };
        let operation_id = state.persistent.repairs[index].operation_id.clone();
        let proposal_id = state.persistent.repairs[index].proposal_id.clone();
        let proposal_index = proposal_id
            .as_ref()
            .map(|proposal_id| {
                state
                    .persistent
                    .proposals
                    .iter()
                    .position(|proposal| proposal.proposal_id == *proposal_id)
                    .ok_or_else(|| anyhow!("unknown proposal {proposal_id}"))
            })
            .transpose()?;
        if supersession == ValidationRepairSupersession::RetryUnchanged {
            let validation = state
                .persistent
                .integration
                .validation
                .as_mut()
                .ok_or_else(|| {
                    anyhow!(
                        "clean validation repair has no failed validation record for exact integration {integration_oid}"
                    )
                })?;
            if validation.oid != integration_oid || validation.success != Some(false) {
                bail!(
                    "clean validation repair cannot retry stale validation outcome {:?} for {} while exact integration {integration_oid} is pending",
                    validation.success,
                    validation.oid
                );
            }
            // Clear validation.success in the same durable transition as retiring the repair so
            // pending-publication recovery won't recreate it.
            validation.success = None;
            state.persistent.integration.validated_oid = None;
        }
        state.persistent.repairs[index].clean_validation_retry =
            supersession == ValidationRepairSupersession::RetryUnchanged;
        state.persistent.repairs[index].status = RepairStatus::Superseded;
        let status = if let Some((proposal_id, proposal_index)) = proposal_id.zip(proposal_index) {
            let status = ProposalStatus::Integrated {
                integration_oid: integration_oid.to_owned(),
            };
            state.persistent.proposals[proposal_index].status = status.clone();
            Some((proposal_id, status))
        } else {
            None
        };
        // Transition to Idle in the same durable write so a restart never sees a terminal repair
        // under an active phase and relaunches it.
        let _ = shared.set_phase_locked(&mut state, ManagerPhase::Idle)?;
        if let Some((proposal_id, status)) = &status {
            shared.record_event_locked(
                &mut state,
                ManagerEventKind::ProposalStatusChanged {
                    proposal_id: proposal_id.clone(),
                    status: status.clone(),
                },
            )?;
        }
        Some(operation_id)
    };
    if let Some(operation_id) = changed {
        shared.changed.notify_all();
        shared.record_event(ManagerEventKind::Diagnostic {
            message: format!(
                "superseded pending validation repair {operation_id} for exact integration {integration_oid}"
            ),
        })?;
        return Ok(Some(operation_id));
    }
    Ok(None)
}

pub(super) fn return_clean_validation_repair_to_pipeline(
    shared: &Shared,
    operation_id: &str,
    integration_oid: &str,
) -> Result<()> {
    let superseded = supersede_pending_validation_repair(
        shared,
        integration_oid,
        Some(operation_id),
        ValidationRepairSupersession::RetryUnchanged,
    )?;
    if superseded.as_deref() != Some(operation_id) {
        bail!(
            "clean validation repair {operation_id} no longer matches the pending repair for exact integration {integration_oid}"
        );
    }
    shared.record_event(ManagerEventKind::Waiting {
        reason: format!(
            "automatic validation repair {operation_id} completed successfully without source changes; returning exact integration {integration_oid} to the authoritative validation pipeline instead of launching another repair response"
        ),
    })?;
    Ok(())
}

/// Retained Cargo target trees (`CARGO_TARGET_DIR` and derived fault-injection target); all other
/// ignored/untracked files are wiped on reset.
/// Reuse across `git reset --hard` rollbacks is sound because `CARGO_INCREMENTAL=0` leaves no
/// partial artifacts, reset writes changed files afresh (newer mtime triggers rebuild), and
/// untouched files have identical bytes.
// gate-output: build trees the manager keeps or empties between validations, never reads
pub(super) const RETAINED_BUILD_TREES: [&str; 2] = ["target", ".artifacts/fault-target"];

/// Discard retained build trees for a cold build above this threshold (~40 GiB per full build,
/// leaving room for stale dependency/removed-app residue across landings without tripping on one
/// build).
/// Checked before every gate so the scratch worktree holds at most this budget plus one gate's
/// growth.
pub(super) const RETAINED_BUILD_TREE_BUDGET_BYTES: u64 = 64 * 1024 * 1024 * 1024;

/// Where one retained build tree stands, found without following a link at
/// any component of its path.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum BuildTreeEntry {
    Absent,
    Directory(PathBuf),
    /// The first component that is not a real directory: a link, a file, or
    /// anything else a gate may have left where a build tree belongs.
    Foreign(PathBuf),
}

pub(super) fn build_tree_entry(worktree: &Path, relative: &str) -> Result<BuildTreeEntry> {
    let mut path = worktree.to_path_buf();
    for component in relative.split('/') {
        path.push(component);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => return Ok(BuildTreeEntry::Foreign(path)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(BuildTreeEntry::Absent)
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("inspect build tree path {}", path.display()))
            }
        }
    }
    Ok(BuildTreeEntry::Directory(path))
}

pub(super) fn clear_validation_outputs(worktree: &Path) -> Result<()> {
    for relative in RETAINED_BUILD_TREES {
        match build_tree_entry(worktree, relative)? {
            BuildTreeEntry::Absent => {}
            BuildTreeEntry::Directory(path) => fs::remove_dir_all(&path)
                .with_context(|| format!("remove build tree {}", path.display()))?,
            BuildTreeEntry::Foreign(path) => {
                bail!(
                    "build tree path {} must be a real directory",
                    path.display()
                )
            }
        }
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum BuildTreePreparation {
    Reused,
    /// The trees were removed, and why, so the cold build that follows is
    /// explained where a person reads the manager's history.
    Discarded(String),
}

/// Remove top-level release executables on reuse so renamed/removed targets aren't picked up by
/// publication.
pub(super) fn prepare_retained_build_trees(worktree: &Path) -> Result<BuildTreePreparation> {
    prepare_retained_build_trees_within(worktree, RETAINED_BUILD_TREE_BUDGET_BYTES)
}

pub(super) fn prepare_retained_build_trees_within(
    worktree: &Path,
    budget_bytes: u64,
) -> Result<BuildTreePreparation> {
    let mut trees = Vec::new();
    for relative in RETAINED_BUILD_TREES {
        match build_tree_entry(worktree, relative)? {
            BuildTreeEntry::Absent => {}
            BuildTreeEntry::Directory(path) => trees.push(path),
            BuildTreeEntry::Foreign(path) => {
                bail!(
                    "build tree path {} must be a real directory",
                    path.display()
                )
            }
        }
    }
    let mut counted = HashSet::new();
    let mut bytes = 0_u64;
    for tree in &trees {
        match disk_bytes_below(tree, &mut counted) {
            Ok(tree_bytes) => bytes = bytes.saturating_add(tree_bytes),
            Err(error) => {
                clear_validation_outputs(worktree)?;
                return Ok(BuildTreePreparation::Discarded(format!(
                    "the size of the retained Cargo build trees could not be measured, so they were removed and this gate builds from scratch: {error:#}"
                )));
            }
        }
    }
    if bytes > budget_bytes {
        clear_validation_outputs(worktree)?;
        return Ok(BuildTreePreparation::Discarded(format!(
            "the retained Cargo build trees occupied {} MiB, over their {} MiB budget, so they were removed and this gate builds from scratch",
            bytes / (1024 * 1024),
            budget_bytes / (1024 * 1024)
        )));
    }
    for tree in &trees {
        remove_release_executables(&tree.join("release"))?;
    }
    Ok(BuildTreePreparation::Reused)
}

/// The disk a directory tree occupies, never following a link and counting
/// a file with several names once.
pub(super) fn disk_bytes_below(root: &Path, counted: &mut HashSet<(u64, u64)>) -> Result<u64> {
    let mut bytes = 0_u64;
    let mut pending = vec![root.to_path_buf()];
    while let Some(path) = pending.pop() {
        let metadata = fs::symlink_metadata(&path)
            .with_context(|| format!("inspect build tree entry {}", path.display()))?;
        if metadata.nlink() > 1 && !counted.insert((metadata.dev(), metadata.ino())) {
            continue;
        }
        bytes = bytes.saturating_add(metadata.blocks().saturating_mul(512));
        if metadata.is_dir() {
            for entry in fs::read_dir(&path)
                .with_context(|| format!("list build tree directory {}", path.display()))?
            {
                pending.push(entry?.path());
            }
        }
    }
    Ok(bytes)
}

fn remove_release_executables(release: &Path) -> Result<()> {
    match fs::symlink_metadata(release) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => {
            return fs::remove_file(release)
                .with_context(|| format!("remove foreign release path {}", release.display()))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("inspect release directory {}", release.display()))
        }
    }
    for entry in fs::read_dir(release)
        .with_context(|| format!("list release directory {}", release.display()))?
    {
        let path = entry?.path();
        let metadata = fs::symlink_metadata(&path)
            .with_context(|| format!("inspect release output {}", path.display()))?;
        if metadata.file_type().is_symlink()
            || (metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        {
            fs::remove_file(&path)
                .with_context(|| format!("remove previous release output {}", path.display()))?;
        }
    }
    Ok(())
}

/// How many genuine gate rejections in a row one batch may collect before the
/// manager stops for a person. Resuming allows as many again.
pub(super) const VALIDATION_FAILURES_BEFORE_A_PERSON_DECIDES: u32 = 5;

/// Why the batch waits for a person instead of going to one more repair, or
/// `None` while automatic repairs may go on. The repair itself is registered
/// either way, so resuming carries on with it.
fn repeated_validation_failure_hold(state: &PersistentState) -> Option<(String, String)> {
    let failures = state.validation_failures_since_merge;
    if failures == 0 || !failures.is_multiple_of(VALIDATION_FAILURES_BEFORE_A_PERSON_DECIDES) {
        return None;
    }
    let log = state
        .integration
        .validation
        .as_ref()
        .map(|validation| {
            format!(
                " The last output is at {}.",
                validation.output_path.display()
            )
        })
        .unwrap_or_default();
    Some((
        bounded(&format!(
            "The changes waiting to land failed their checks {failures} times in a row, and no \
             automatic repair fixed them. Merging has stopped until you decide how to go on"
        )),
        bounded(&format!(
            "Read the repair chat to see what was tried.{log} To let the automatic repairs try \
             up to {VALIDATION_FAILURES_BEFORE_A_PERSON_DECIDES} more times, run this in {}: \
             target/release/seeddesk-merge-manager --repo \"$PWD\" resume",
            state.repository_root.display()
        )),
    ))
}

pub(super) fn register_validation_failure(shared: &Shared, integration_oid: &str) -> Result<()> {
    let log = failed_validation_log(shared, integration_oid);
    let capacity = current_repair_capacity(shared)?;
    let enabled = enabled_providers(shared)?;
    let new_operation_id = Uuid::new_v4().to_string();
    let operation_id = {
        let mut state = shared.lock_state()?;
        // A batch made only of what asset repositories gained elsewhere has no
        // proposal; its repair belongs to none.
        let owner = state
            .persistent
            .proposals
            .iter()
            .rev()
            .find(|proposal| matches!(proposal.status, ProposalStatus::Integrated { .. }))
            .cloned();
        if owner.is_none() && !validated_repository_work(&state.persistent).0 {
            bail!("validation failure has no integrated proposal owner");
        }
        let owner_id = owner.as_ref().map(|owner| owner.proposal_id.clone());
        let existing_operation_id = state
            .persistent
            .repairs
            .iter()
            .find(|repair| {
                repair.operation == GitOperationKind::ValidationFailure
                    && repair.proposal_id == owner_id
                    && repair.before_oid == integration_oid
                    && repair.status == RepairStatus::AwaitingEdits
                    && repair.resulting_oid.is_none()
            })
            .map(|repair| repair.operation_id.clone());
        let operation_id = existing_operation_id.unwrap_or_else(|| new_operation_id.clone());
        let mut escalation = None;
        let mut waiting_for_capacity = None;
        let hold = repeated_validation_failure_hold(&state.persistent);
        if !state
            .persistent
            .repairs
            .iter()
            .any(|repair| repair.operation_id == operation_id)
        {
            let predecessor = state
                .persistent
                .repairs
                .iter()
                .rev()
                .find(|repair| {
                    repair.proposal_id == owner_id && repair.continues_at(integration_oid)
                })
                .cloned();
            // The commit's originating chat keeps the repair so every model escalation shares one
            // conversation.
            // For any asset repo integrated since, the Mutator opens and registers a worktree at
            // repair start before dispatching.
            let repositories = integrated_repair_repositories(&state.persistent);
            let inherited_chat = predecessor
                .as_ref()
                .and_then(|predecessor| predecessor.repair_chat.clone())
                .filter(|binding| binding.worktree.is_dir())
                .map(|binding| RepairChatBinding {
                    base_oid: integration_oid.to_owned(),
                    repositories: binding
                        .repositories
                        .into_iter()
                        .filter(|worktree| {
                            repositories
                                .iter()
                                .any(|repository| repository.name == worktree.name)
                        })
                        .collect(),
                    ..binding
                });
            // Successor repairs escalate up the picker from the predecessor's model; first repairs
            // use the proposal's model (escalating only if unlaunchable) or the top enabled row if
            // proposal-less.
            let (from, mut exhausted_terminal_models, mut unknown_usage_terminal_failures) =
                match &predecessor {
                    Some(predecessor) => (
                        Some(predecessor.model),
                        predecessor.exhausted_terminal_models.clone(),
                        predecessor.unknown_usage_terminal_failures.clone(),
                    ),
                    None => (None, Vec::new(), Vec::new()),
                };
            if let Some(from) = from {
                record_failed_model(
                    &capacity,
                    from,
                    &mut exhausted_terminal_models,
                    &mut unknown_usage_terminal_failures,
                );
            }
            let model = match (&predecessor, &owner) {
                (None, Some(owner)) => owner.model,
                _ => match choose_repair_model(
                    shared.pick_repair_model,
                    &capacity,
                    &enabled,
                    from,
                    &exhausted_terminal_models,
                    &unknown_usage_terminal_failures,
                ) {
                    RepairModelOutcome::Model(next) => {
                        if let Some(from) = from {
                            escalation = Some((from, next));
                        }
                        next
                    }
                    RepairModelOutcome::Wait(wait) => {
                        waiting_for_capacity = Some(wait);
                        // The wait ends with the launch check, which moves
                        // the repair to a model that can run.
                        from.unwrap_or(RepairModel::PICKER[0])
                    }
                },
            };
            let backend = match (&predecessor, &owner) {
                (Some(predecessor), _) if predecessor.model == model => predecessor.backend,
                (None, Some(owner)) => owner.backend,
                _ => model
                    .recorded_backend()
                    .ok_or_else(|| anyhow!("the validation repair model has no backend"))?,
            };
            // A chat that carries on holds what its earlier models tried, so
            // the next one is told it is not the first. A new chat starts over.
            let attempt = predecessor
                .as_ref()
                .filter(|_| inherited_chat.is_some())
                .map_or(0, |predecessor| predecessor.attempt);
            let failure = validation_failure_context(&state.persistent, log.as_deref());
            let protected = state.persistent.stable_repair_authorization.clone();
            make_repair_room(
                &shared.paths.archive_path,
                &mut state.persistent.repairs,
                protected.as_deref(),
            )?;
            // Only the repair at work needs its context; the settled ones
            // would carry theirs in every snapshot.
            for settled in &mut state.persistent.repairs {
                if matches!(
                    settled.status,
                    RepairStatus::Approved | RepairStatus::Rejected | RepairStatus::Superseded
                ) {
                    settled.failure = None;
                }
            }
            state.persistent.repairs.push(RepairRecord {
                operation_id: operation_id.clone(),
                operation: GitOperationKind::ValidationFailure,
                proposal_id: owner_id.clone(),
                backend,
                model,
                exhausted_terminal_models,
                unknown_usage_terminal_failures,
                clean_validation_retry: false,
                before_oid: integration_oid.to_owned(),
                target_oid: integration_oid.to_owned(),
                resulting_oid: None,
                status: RepairStatus::AwaitingEdits,
                attempt,
                returned_results: 0,
                created_unix_ms: unix_millis(),
                repair_chat: inherited_chat,
                instruction_id: None,
                notice: None,
                repositories,
                failure: Some(failure),
            });
        }
        let proposal_status = ProposalStatus::AwaitingConflictRepair {
            operation_id: operation_id.clone(),
        };
        if let Some(owner_id) = &owner_id {
            find_proposal_mut(&mut state.persistent.proposals, owner_id)?.status =
                proposal_status.clone();
        }
        if let Some((reason, recovery)) = hold {
            // The same durable write that registers the repair holds it, so no
            // window and no restart sees it running first.
            let _ = shared.set_phase_locked(
                &mut state,
                ManagerPhase::Blocked {
                    reason: reason.clone(),
                    recovery: recovery.clone(),
                },
            )?;
            shared
                .record_event_locked(&mut state, ManagerEventKind::Blocked { reason, recovery })?;
        } else if let Some(wait) = waiting_for_capacity {
            set_repair_capacity_wait_locked(shared, &mut state, &operation_id, wait)?;
        } else {
            set_repair_chat_phase_locked(shared, &mut state, &operation_id)?;
        }
        if let Some((from, to)) = escalation {
            shared.record_event_locked(
                &mut state,
                ManagerEventKind::RepairModelEscalated {
                    operation_id: operation_id.clone(),
                    from,
                    to,
                    reason: "the preceding repair did not pass authoritative validation".to_owned(),
                },
            )?;
        }
        if let Some(proposal_id) = owner_id {
            shared.record_event_locked(
                &mut state,
                ManagerEventKind::ProposalStatusChanged {
                    proposal_id,
                    status: proposal_status,
                },
            )?;
        }
        operation_id
    };
    let _ = operation_id;
    shared.changed.notify_all();
    Ok(())
}
