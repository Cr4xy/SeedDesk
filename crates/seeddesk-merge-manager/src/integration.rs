use super::*;

pub(super) fn initialize_integration_if_needed(
    shared: &Shared,
    observation: &CanonicalObservation,
) -> Result<IntegrationInitializationProgress> {
    let _git_guard = shared
        .git_operation
        .lock()
        .map_err(|_| anyhow!("merge-manager Git lock was poisoned"))?;
    let integration_oid = {
        let state = shared.lock_state()?;
        state.persistent.integration.oid.clone()
    };
    if let Some(expected_oid) = integration_oid {
        let scratch_matches = match scratch_is_same_repository(shared) {
            Ok(matches) => matches,
            Err(error) => {
                wait_for_retryable_operation(
                    shared,
                    RetryableOperationKind::SynchronizeCanonical,
                    None,
                    &expected_oid,
                    &format!("manager scratch identity could not be inspected: {error:#}"),
                )?;
                return Ok(IntegrationInitializationProgress::Waiting);
            }
        };
        if !scratch_matches {
            if let Err(error) = recreate_scratch_worktree(shared, &expected_oid) {
                wait_for_retryable_operation(
                    shared,
                    RetryableOperationKind::SynchronizeCanonical,
                    None,
                    &expected_oid,
                    &format!("manager scratch worktree could not be recreated: {error:#}"),
                )?;
                return Ok(IntegrationInitializationProgress::Waiting);
            }
            if let Err(error) = ensure_shared_vm_cache(shared) {
                wait_for_vm_cache_prerequisite(shared, &expected_oid, &error)?;
                return Ok(IntegrationInitializationProgress::Waiting);
            }
            return Ok(IntegrationInitializationProgress::Progressed);
        }
        let actual_oid = match git_stdout(&shared.paths.scratch_worktree, ["rev-parse", "HEAD"]) {
            Ok(oid) => oid,
            Err(error) => {
                wait_for_retryable_operation(
                    shared,
                    RetryableOperationKind::SynchronizeCanonical,
                    None,
                    &expected_oid,
                    &format!("manager scratch HEAD could not be inspected: {error:#}"),
                )?;
                return Ok(IntegrationInitializationProgress::Waiting);
            }
        };
        if actual_oid != expected_oid {
            let safe_landed_advance = if actual_oid == observation.oid {
                let quiescent = match scratch_is_quiescent(&shared.paths.scratch_worktree) {
                    Ok(quiescent) => quiescent,
                    Err(error) => {
                        wait_for_retryable_operation(
                            shared,
                            RetryableOperationKind::SynchronizeCanonical,
                            None,
                            &expected_oid,
                            &format!("manager scratch readiness could not be inspected: {error:#}"),
                        )?;
                        return Ok(IntegrationInitializationProgress::Waiting);
                    }
                };
                if !quiescent {
                    wait_for_retryable_operation(
                        shared,
                        RetryableOperationKind::SynchronizeCanonical,
                        None,
                        &expected_oid,
                        &format!(
                            "manager scratch {} reached canonical HEAD but still contains uncommitted, untracked, or in-progress Git work and was preserved",
                            shared.paths.scratch_worktree.display()
                        ),
                    )?;
                    return Ok(IntegrationInitializationProgress::Waiting);
                }
                match is_ancestor(&shared.paths.repository_root, &expected_oid, &actual_oid) {
                    Ok(ancestor) => ancestor,
                    Err(error) => {
                        wait_for_retryable_operation(
                            shared,
                            RetryableOperationKind::SynchronizeCanonical,
                            None,
                            &expected_oid,
                            &format!("manager scratch ancestry could not be inspected: {error:#}"),
                        )?;
                        return Ok(IntegrationInitializationProgress::Waiting);
                    }
                }
            } else {
                false
            };
            if safe_landed_advance {
                let from_oid = shared
                    .lock_state()?
                    .persistent
                    .canonical
                    .integration_base_oid
                    .clone()
                    .unwrap_or_else(|| expected_oid.clone());
                if !shared.begin_transaction(ManagerPhase::SyncingCanonical {
                    from_oid,
                    onto_oid: actual_oid.clone(),
                })? {
                    return Ok(IntegrationInitializationProgress::Waiting);
                }
                update_integration_reference(shared, &actual_oid)?;
                mark_landed_through(shared, &actual_oid)?;
                update_synced_state(shared, &actual_oid, &actual_oid)?;
                return Ok(IntegrationInitializationProgress::Progressed);
            }
            bail!(
                "manager scratch worktree moved externally from {expected_oid} to {actual_oid}; refusing to guess"
            );
        }
        let scratch_is_quiescent = match scratch_is_quiescent(&shared.paths.scratch_worktree) {
            Ok(quiescent) => quiescent,
            Err(error) => {
                wait_for_retryable_operation(
                    shared,
                    RetryableOperationKind::SynchronizeCanonical,
                    None,
                    &expected_oid,
                    &format!("manager scratch readiness could not be inspected: {error:#}"),
                )?;
                return Ok(IntegrationInitializationProgress::Waiting);
            }
        };
        if !scratch_is_quiescent {
            wait_for_retryable_operation(
                shared,
                RetryableOperationKind::SynchronizeCanonical,
                None,
                &expected_oid,
                &format!(
                    "manager scratch {} contains uncommitted, untracked, or in-progress Git work and was preserved",
                    shared.paths.scratch_worktree.display()
                ),
            )?;
            return Ok(IntegrationInitializationProgress::Waiting);
        }
        if let Err(error) = update_integration_reference(shared, &expected_oid) {
            wait_for_retryable_operation(
                shared,
                RetryableOperationKind::SynchronizeCanonical,
                None,
                &expected_oid,
                &format!("exact integration ref could not be refreshed: {error:#}"),
            )?;
            return Ok(IntegrationInitializationProgress::Waiting);
        }
        if let Err(error) = verify_scratch_identity(shared) {
            wait_for_retryable_operation(
                shared,
                RetryableOperationKind::SynchronizeCanonical,
                None,
                &expected_oid,
                &format!("manager scratch identity could not be verified: {error:#}"),
            )?;
            return Ok(IntegrationInitializationProgress::Waiting);
        }
        if let Err(error) = ensure_shared_vm_cache(shared) {
            wait_for_vm_cache_prerequisite(shared, &expected_oid, &error)?;
            return Ok(IntegrationInitializationProgress::Waiting);
        }
        return Ok(IntegrationInitializationProgress::Ready);
    }

    let prestate_scratch_matches = match scratch_is_same_repository(shared) {
        Ok(matches) => matches,
        Err(error) => {
            wait_for_retryable_operation(
                shared,
                RetryableOperationKind::SynchronizeCanonical,
                None,
                &observation.oid,
                &format!("pre-state manager scratch could not be inspected: {error:#}"),
            )?;
            return Ok(IntegrationInitializationProgress::Waiting);
        }
    };
    if prestate_scratch_matches {
        let scratch_head = match git_stdout(&shared.paths.scratch_worktree, ["rev-parse", "HEAD"]) {
            Ok(head) => head,
            Err(error) => {
                wait_for_retryable_operation(
                    shared,
                    RetryableOperationKind::SynchronizeCanonical,
                    None,
                    &observation.oid,
                    &format!("pre-state manager scratch HEAD could not be inspected: {error:#}"),
                )?;
                return Ok(IntegrationInitializationProgress::Waiting);
            }
        };
        let scratch_is_quiescent = match scratch_is_quiescent(&shared.paths.scratch_worktree) {
            Ok(quiescent) => quiescent,
            Err(error) => {
                wait_for_retryable_operation(
                    shared,
                    RetryableOperationKind::SynchronizeCanonical,
                    None,
                    &observation.oid,
                    &format!(
                        "pre-state manager scratch readiness could not be inspected: {error:#}"
                    ),
                )?;
                return Ok(IntegrationInitializationProgress::Waiting);
            }
        };
        if !scratch_is_quiescent {
            wait_for_retryable_operation(
                shared,
                RetryableOperationKind::SynchronizeCanonical,
                None,
                &observation.oid,
                &format!(
                    "pre-state manager scratch {} was preserved because initialization requires a clean worktree with no Git operation in progress",
                    shared.paths.scratch_worktree.display(),
                ),
            )?;
            return Ok(IntegrationInitializationProgress::Waiting);
        }
        let initialize_result = if scratch_head == observation.oid {
            update_integration_reference(shared, &observation.oid)
        } else if uninitialized_scratch_can_follow_canonical(&shared.lock_state()?.persistent) {
            // Crash recovery: a crash before persisting the first integration OID can leave a
            // detached scratch and private integration ref at an older canonical commit. With no
            // durable integration, repair, validation, or publication evidence, resetting a clean
            // scratch to the new canonical commit loses no work.
            reset_scratch_to_locked(shared, &observation.oid)
        } else {
            wait_for_retryable_operation(
                shared,
                RetryableOperationKind::SynchronizeCanonical,
                None,
                &observation.oid,
                &format!(
                    "pre-state manager scratch {} at {} was preserved because durable state does not prove that it contains no integration work",
                    shared.paths.scratch_worktree.display(),
                    scratch_head,
                ),
            )?;
            return Ok(IntegrationInitializationProgress::Waiting);
        };
        if let Err(error) = initialize_result {
            wait_for_retryable_operation(
                shared,
                RetryableOperationKind::SynchronizeCanonical,
                None,
                &observation.oid,
                &format!("initial manager scratch could not follow canonical source: {error:#}"),
            )?;
            return Ok(IntegrationInitializationProgress::Waiting);
        }
    } else {
        if let Err(error) = recreate_scratch_worktree(shared, &observation.oid) {
            wait_for_retryable_operation(
                shared,
                RetryableOperationKind::SynchronizeCanonical,
                None,
                &observation.oid,
                &format!("initial manager scratch could not be created: {error:#}"),
            )?;
            return Ok(IntegrationInitializationProgress::Waiting);
        }
    }
    if let Err(error) = ensure_shared_vm_cache(shared) {
        wait_for_vm_cache_prerequisite(shared, &observation.oid, &error)?;
        return Ok(IntegrationInitializationProgress::Waiting);
    }
    {
        let mut state = shared.lock_state()?;
        state.persistent.canonical.integration_base_oid = Some(observation.oid.clone());
        state.persistent.integration.oid = Some(observation.oid.clone());
        invalidate_integration_validation(&mut state.persistent);
        reset_validation_failures(&mut state.persistent);
        clear_dependency_approval_locked(shared, &mut state)?;
        shared.persist_locked(&state)?;
    }
    shared.record_event(ManagerEventKind::Diagnostic {
        message: format!("initialized integration worktree at {}", observation.oid),
    })?;
    Ok(IntegrationInitializationProgress::Progressed)
}

pub(super) fn scratch_is_same_repository(shared: &Shared) -> Result<bool> {
    scratch_matches_manager_topology(&shared.paths)
}

pub(super) fn read_manager_git_pointer(path: &Path, label: &str) -> Result<Option<String>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("inspect {label} {}", path.display()))
        }
    };
    if metadata.file_type().is_symlink()
        || !metadata.is_file()
        || metadata.len() == 0
        || metadata.len() > MAX_GIT_POINTER_BYTES
    {
        return Ok(None);
    }
    #[allow(clippy::disallowed_methods)]
    // host-open: opens with O_NONBLOCK and checks the descriptor, so it never waits
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("open {label} {}", path.display()))?;
    let mut contents = String::new();
    Read::by_ref(&mut file)
        .take(MAX_GIT_POINTER_BYTES + 1)
        .read_to_string(&mut contents)
        .with_context(|| format!("read {label} {}", path.display()))?;
    if contents.len() as u64 != metadata.len() {
        bail!("{label} {} changed while it was read", path.display());
    }
    Ok(Some(contents.trim().to_owned()))
}

pub(super) fn scratch_matches_manager_topology(paths: &ManagerPaths) -> Result<bool> {
    let metadata = match fs::symlink_metadata(&paths.scratch_worktree) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error).context("inspect manager scratch worktree"),
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Ok(false);
    }
    let scratch_root = canonical_existing(&paths.scratch_worktree)?;
    let git_pointer_path = scratch_root.join(".git");
    let Some(git_pointer) =
        read_manager_git_pointer(&git_pointer_path, "manager scratch Git pointer")?
    else {
        return Ok(false);
    };
    let Some(reported_private) = git_pointer.strip_prefix("gitdir: ") else {
        return Ok(false);
    };
    let reported_private = PathBuf::from(reported_private);
    let reported_private = if reported_private.is_absolute() {
        reported_private
    } else {
        scratch_root.join(reported_private)
    };
    let private_git_directory = match canonical_existing(&reported_private) {
        Ok(path) => path,
        Err(_) => return Ok(false),
    };
    let worktrees_directory =
        match canonical_existing(&paths.git_common_directory.join("worktrees")) {
            Ok(path) => path,
            Err(_) => return Ok(false),
        };
    if private_git_directory.parent() != Some(worktrees_directory.as_path()) {
        return Ok(false);
    }
    let Some(backlink) = read_manager_git_pointer(
        &private_git_directory.join("gitdir"),
        "manager scratch Git backlink",
    )?
    else {
        return Ok(false);
    };
    let backlink = PathBuf::from(backlink);
    let backlink = if backlink.is_absolute() {
        backlink
    } else {
        private_git_directory.join(backlink)
    };
    let backlink = match canonical_existing(&backlink) {
        Ok(backlink) => backlink,
        Err(_) => return Ok(false),
    };
    let git_pointer_path = match canonical_existing(&git_pointer_path) {
        Ok(git_pointer_path) => git_pointer_path,
        Err(_) => return Ok(false),
    };
    if backlink != git_pointer_path {
        return Ok(false);
    }
    let top_level = run_git(&scratch_root, ["rev-parse", "--show-toplevel"])?;
    if !top_level.status.success()
        || canonical_existing(Path::new(top_level.stdout.trim()))
            .ok()
            .as_ref()
            != Some(&scratch_root)
    {
        return Ok(false);
    }
    let output = run_git(&paths.scratch_worktree, ["rev-parse", "--git-common-dir"])?;
    if !output.status.success() {
        return Ok(false);
    }
    let reported = PathBuf::from(output.stdout.trim());
    let common = if reported.is_absolute() {
        reported
    } else {
        paths.scratch_worktree.join(reported)
    };
    if !canonical_existing(&common).is_ok_and(|common| common == paths.git_common_directory) {
        return Ok(false);
    }
    let symbolic_head = run_git(&paths.scratch_worktree, ["symbolic-ref", "--quiet", "HEAD"])?;
    match symbolic_head.status.code() {
        Some(0) => Ok(false),
        Some(1)
            if symbolic_head.stdout.trim().is_empty() && symbolic_head.stderr.trim().is_empty() =>
        {
            Ok(true)
        }
        _ => bail!(
            "inspect whether manager scratch HEAD is detached: {}",
            summarize_git_output(&symbolic_head)
        ),
    }
}

pub(super) fn scratch_is_quiescent(worktree: &Path) -> Result<bool> {
    Ok(worktree_is_clean(worktree)? && canonical_git_operation(worktree)?.is_none())
}

pub(super) fn recreate_scratch_worktree(shared: &Shared, oid: &str) -> Result<()> {
    if !scratch_path_is_absent_or_empty(&shared.paths.scratch_worktree)? {
        bail!(
            "refusing to replace foreign or nonempty scratch path {}",
            shared.paths.scratch_worktree.display()
        );
    }
    recreate_scratch_worktree_with_reference(shared, oid, true, false)
}

pub(super) fn recreate_scratch_worktree_with_reference(
    shared: &Shared,
    oid: &str,
    advance_reference: bool,
    replace_existing: bool,
) -> Result<()> {
    // The manager replaces only the checkout it owns: the one in its state
    // directory, or the one its integration storage placement moved out of it.
    if !shared
        .paths
        .scratch_worktree
        .starts_with(&shared.paths.state_directory)
        && shared.paths.scratch_worktree
            != recorded_integration_worktree(
                &shared.paths.state_directory,
                &shared.paths.git_common_directory,
            )?
    {
        bail!("manager scratch worktree is neither in its private state directory nor where its integration storage was placed");
    }
    match fs::symlink_metadata(&shared.paths.scratch_worktree) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => bail!(
            "refusing to replace unsafe scratch path {}",
            shared.paths.scratch_worktree.display()
        ),
        Ok(_) if !replace_existing => bail!(
            "refusing to replace existing scratch path {} during exact repair reconstruction",
            shared.paths.scratch_worktree.display()
        ),
        Ok(_) => {
            if !scratch_is_same_repository(shared)? {
                bail!(
                    "refusing to replace unverified scratch path {}",
                    shared.paths.scratch_worktree.display()
                );
            }
            let _ = run_git_os(
                &shared.paths.repository_root,
                [
                    OsString::from("worktree"),
                    OsString::from("remove"),
                    OsString::from("--force"),
                    shared.paths.scratch_worktree.as_os_str().to_os_string(),
                ],
            );
            if shared.paths.scratch_worktree.exists() {
                fs::remove_dir_all(&shared.paths.scratch_worktree).with_context(|| {
                    format!(
                        "remove partial manager scratch {}",
                        shared.paths.scratch_worktree.display()
                    )
                })?;
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("inspect manager scratch path"),
    }
    git_success(
        &shared.paths.repository_root,
        ["worktree", "prune"],
        "prune stale manager worktree metadata",
    )?;
    if advance_reference {
        update_integration_reference(shared, oid)?;
    }
    let output = run_git_os(
        &shared.paths.repository_root,
        [
            OsString::from("worktree"),
            OsString::from("add"),
            OsString::from("--detach"),
            shared.paths.scratch_worktree.as_os_str().to_os_string(),
            OsString::from(oid),
        ],
    )?;
    if output.status.success() {
        return Ok(());
    }
    let failure = summarize_git_output(&output);
    let _ = run_git_os(
        &shared.paths.repository_root,
        [
            OsString::from("worktree"),
            OsString::from("remove"),
            OsString::from("--force"),
            shared.paths.scratch_worktree.as_os_str().to_os_string(),
        ],
    );
    if fs::symlink_metadata(&shared.paths.scratch_worktree)
        .is_ok_and(|metadata| !metadata.file_type().is_symlink() && metadata.is_dir())
        && fs::read_dir(&shared.paths.scratch_worktree)
            .is_ok_and(|mut entries| entries.next().is_none())
    {
        let _ = fs::remove_dir(&shared.paths.scratch_worktree);
    }
    bail!("create manager integration worktree: {failure}")
}

pub(super) fn verify_scratch_identity(shared: &Shared) -> Result<()> {
    let scratch_root = canonical_existing(&shared.paths.scratch_worktree)?;
    let actual_root = canonical_existing(Path::new(&git_stdout(
        &scratch_root,
        ["rev-parse", "--show-toplevel"],
    )?))?;
    if scratch_root != actual_root {
        bail!(
            "manager scratch path {} resolves to unexpected Git root {}",
            scratch_root.display(),
            actual_root.display()
        );
    }
    open_chat_worktree(&shared.paths.git_common_directory, &scratch_root)?;
    let expected = {
        let state = shared.lock_state()?;
        state
            .persistent
            .integration
            .oid
            .clone()
            .ok_or_else(|| anyhow!("integration OID disappeared"))?
    };
    let actual = git_stdout(&scratch_root, ["rev-parse", "HEAD"])?;
    if actual != expected {
        bail!(
            "manager scratch worktree moved externally from {expected} to {actual}; refusing to guess"
        );
    }
    Ok(())
}

pub(super) fn synchronize_canonical(
    shared: &Shared,
    observation: &CanonicalObservation,
) -> Result<CanonicalSynchronizationProgress> {
    let (base_oid, integration_oid) = {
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
        )
    };
    if observation.oid == base_oid {
        return Ok(CanonicalSynchronizationProgress::NotNeeded);
    }

    let integration_is_landed = match is_ancestor(
        &shared.paths.repository_root,
        &integration_oid,
        &observation.oid,
    ) {
        Ok(is_landed) => is_landed,
        Err(error) => {
            wait_for_retryable_operation(
                shared,
                RetryableOperationKind::SynchronizeCanonical,
                None,
                &integration_oid,
                &format!("canonical ancestry could not be inspected: {error:#}"),
            )?;
            return Ok(CanonicalSynchronizationProgress::Halted);
        }
    };
    if integration_is_landed {
        if !shared.begin_transaction(ManagerPhase::SyncingCanonical {
            from_oid: base_oid.clone(),
            onto_oid: observation.oid.clone(),
        })? {
            return Ok(CanonicalSynchronizationProgress::Halted);
        }
        reset_scratch_to(shared, &observation.oid)?;
        mark_landed_through(shared, &observation.oid)?;
        update_synced_state(shared, &observation.oid, &observation.oid)?;
        return Ok(CanonicalSynchronizationProgress::Progressed);
    }
    let canonical_descends_from_base =
        match is_ancestor(&shared.paths.repository_root, &base_oid, &observation.oid) {
            Ok(descends) => descends,
            Err(error) => {
                wait_for_retryable_operation(
                    shared,
                    RetryableOperationKind::SynchronizeCanonical,
                    None,
                    &integration_oid,
                    &format!("recorded canonical base ancestry could not be inspected: {error:#}"),
                )?;
                return Ok(CanonicalSynchronizationProgress::Halted);
            }
        };
    if !canonical_descends_from_base {
        shared.block(
            format!(
                "canonical history was rewritten: recorded base {base_oid}, observed {}",
                observation.oid
            ),
            "finish or withdraw pending proposals, then explicitly adopt the canonical branch and commit",
        )?;
        return Ok(CanonicalSynchronizationProgress::Halted);
    }
    merge_canonical_into_integration(shared, &integration_oid, &observation.oid)
}

pub(super) fn merge_canonical_into_integration(
    shared: &Shared,
    integration_oid: &str,
    canonical_oid: &str,
) -> Result<CanonicalSynchronizationProgress> {
    let operation_id = Uuid::new_v4().to_string();
    if !shared.begin_transaction(ManagerPhase::MergingCanonical {
        integration_oid: integration_oid.to_owned(),
        canonical_oid: canonical_oid.to_owned(),
    })? {
        return Ok(CanonicalSynchronizationProgress::Halted);
    }
    shared.record_event(ManagerEventKind::GitOperationStarted {
        operation_id: operation_id.clone(),
        operation: GitOperationKind::MergeCanonical,
        before_oid: integration_oid.to_owned(),
        target_oid: canonical_oid.to_owned(),
    })?;
    let _git_guard = shared
        .git_operation
        .lock()
        .map_err(|_| anyhow!("merge-manager Git lock was poisoned"))?;
    let merge_message = synthesized_merge_commit_message(
        &shared.paths.scratch_worktree,
        integration_oid,
        canonical_oid,
        MergeCommitSource::Canonical,
    );
    let history = start_merge_record(shared, integration_oid, canonical_oid, None);
    let output = run_git_with_environment(
        &shared.paths.scratch_worktree,
        [
            "merge",
            "--ff",
            "--no-autostash",
            "--no-progress",
            "--no-edit",
            "-m",
            &merge_message,
            canonical_oid,
        ],
        [
            ("GIT_EDITOR", "true"),
            ("GIT_AUTHOR_NAME", "SeedDesk Merge Manager"),
            ("GIT_AUTHOR_EMAIL", "merge-manager@seeddesk.invalid"),
        ],
    )?;
    finish_merge_record(shared, history, output.status.success());
    if !output.status.success() {
        if operation_in_progress(
            &shared.paths.scratch_worktree,
            GitOperationKind::MergeCanonical,
        )? {
            if merge_has_unmerged_entries(&shared.paths.scratch_worktree)? {
                register_conflict(
                    shared,
                    &operation_id,
                    GitOperationKind::MergeCanonical,
                    None,
                    integration_oid,
                    canonical_oid,
                )?;
                return Ok(CanonicalSynchronizationProgress::Progressed);
            }
            shared.record_event(ManagerEventKind::Waiting {
                reason: bounded(&format!(
                    "canonical merge stopped without conflicts: {}; retaining the exact merge transaction and retrying automatically",
                    summarize_git_output(&output)
                )),
            })?;
            return Ok(CanonicalSynchronizationProgress::Halted);
        }
        let detail = format!(
            "canonical merge failed without leaving a merge to resolve: {}",
            summarize_git_output(&output)
        );
        let head = git_stdout(&shared.paths.scratch_worktree, ["rev-parse", "HEAD"])?;
        let clean = worktree_is_clean(&shared.paths.scratch_worktree)?;
        if head == integration_oid && clean {
            wait_for_retryable_operation(
                shared,
                RetryableOperationKind::SynchronizeCanonical,
                None,
                integration_oid,
                &detail,
            )?;
        } else {
            shared.block(
                format!(
                    "{detail}; manager scratch is now at {head} (clean={clean}), expected exact clean {integration_oid}"
                ),
                format!(
                    "inspect the manager worktree at {} before explicitly resuming",
                    shared.paths.scratch_worktree.display()
                ),
            )?;
        }
        return Ok(CanonicalSynchronizationProgress::Halted);
    }
    let resulting_oid = git_stdout(&shared.paths.scratch_worktree, ["rev-parse", "HEAD"])?;
    if !is_ancestor(
        &shared.paths.repository_root,
        integration_oid,
        &resulting_oid,
    )? || !is_ancestor(&shared.paths.repository_root, canonical_oid, &resulting_oid)?
    {
        bail!(
            "canonical merge result {resulting_oid} does not contain both integration {integration_oid} and canonical {canonical_oid}"
        );
    }
    update_integration_reference(shared, &resulting_oid)?;
    update_synced_state(shared, canonical_oid, &resulting_oid)?;
    shared.record_event(ManagerEventKind::GitOperationFinished {
        operation_id,
        resulting_oid,
    })?;
    Ok(CanonicalSynchronizationProgress::Progressed)
}

pub(super) fn update_synced_state(
    shared: &Shared,
    base_oid: &str,
    integration_oid: &str,
) -> Result<()> {
    let mut state = shared.lock_state()?;
    state.persistent.canonical.integration_base_oid = Some(base_oid.to_owned());
    state.persistent.integration.oid = Some(integration_oid.to_owned());
    invalidate_integration_validation(&mut state.persistent);
    reset_validation_failures(&mut state.persistent);
    clear_dependency_approval_locked(shared, &mut state)?;
    let mut changed_proposals = Vec::new();
    let awaiting = repositories_awaiting_landing(&state.persistent);
    for proposal in &mut state.persistent.proposals {
        if matches!(proposal.status, ProposalStatus::Integrated { .. }) {
            let status =
                if integration_oid == base_oid && !awaits_repository_landing(proposal, &awaiting) {
                    ProposalStatus::Landed {
                        canonical_oid: base_oid.to_owned(),
                    }
                } else {
                    ProposalStatus::Integrated {
                        integration_oid: integration_oid.to_owned(),
                    }
                };
            if proposal.status != status {
                proposal.status = status.clone();
                changed_proposals.push((proposal.proposal_id.clone(), status));
            }
        }
    }
    if changed_proposals.is_empty() {
        shared.persist_locked(&state)?;
    } else {
        for (proposal_id, status) in changed_proposals {
            shared.record_event_locked(
                &mut state,
                ManagerEventKind::ProposalStatusChanged {
                    proposal_id,
                    status,
                },
            )?;
        }
    }
    drop(state);
    shared.changed.notify_all();
    Ok(())
}

pub(super) fn invalidate_integration_validation(state: &mut PersistentState) {
    state.integration.validated_oid = None;
    state.integration.validation = None;
    state.integration.prepared_candidate_id = None;
    state.open_dependency_decline = None;
    invalidate_repository_validation(state);
    synchronize_publication_mirror(state);
}

/// Resets the gate failure count only when a new line of work begins (merging a proposal/canonical,
/// or adopting), never on repair commits. Preserving the count across repair rewrites shows
/// watchers how many times the batch actually failed.
pub(super) fn reset_validation_failures(state: &mut PersistentState) {
    state.validation_failures_since_merge = 0;
    // The failures a gate orders by belong to the line of work that met them.
    // This is where that line ends, so the next one starts with an empty
    // record rather than inheriting a batch it never contained.
    state.validation_environment = new_validation_environment();
}

pub(super) fn synchronize_publication_mirror(state: &mut PersistentState) {
    let durable = state.pending_landing.as_ref().map(|landing| {
        (
            landing.to_oid.clone(),
            landing.expected_candidate_id.clone(),
        )
    });
    if let Some((oid, expected_candidate_id)) = durable {
        state.integration.pending_publication_oid = Some(oid);
        state.integration.expected_canonical_candidate_id = Some(expected_candidate_id);
    } else {
        state.integration.pending_publication_oid = None;
        state.integration.expected_canonical_candidate_id = None;
    }
}

/// Whether `chat_id` already owns an active conflict delegation (one per chat; sibling proposals
/// wait until it settles). Its clean resolution must descend from both delegated inputs, with
/// follow-up commits and renewed delegation allowed.
fn chat_owns_delegated_conflict(proposals: &[ProposalRecord], chat_id: &str) -> bool {
    proposals.iter().any(|proposal| {
        proposal.chat_id == chat_id && matches!(proposal.status, ProposalStatus::Conflict { .. })
    })
}

pub(super) fn integrate_next_proposal(shared: &Shared) -> Result<ProposalIntegrationProgress> {
    let invalid_approval = {
        let mut state = shared.lock_state()?;
        let index = state.persistent.proposals.iter().position(|proposal| {
            proposal.status == ProposalStatus::Queued && durable_approval_error(proposal).is_some()
        });
        if let Some(index) = index {
            let proposal = &mut state.persistent.proposals[index];
            proposal.status = ProposalStatus::Blocked {
                reason: durable_approval_error(proposal)
                    .unwrap_or_else(|| "invalid durable approval evidence".to_owned()),
            };
            let proposal_id = proposal.proposal_id.clone();
            let status = proposal.status.clone();
            shared.record_event_locked(
                &mut state,
                ManagerEventKind::ProposalStatusChanged {
                    proposal_id,
                    status,
                },
            )?;
            true
        } else {
            false
        }
    };
    if invalid_approval {
        shared.changed.notify_all();
        return Ok(ProposalIntegrationProgress::Progressed);
    }
    let (proposal, phase_changed) = {
        let mut state = shared.lock_state()?;
        let Some(index) = state.persistent.proposals.iter().position(|proposal| {
            proposal.status == ProposalStatus::Queued
                && !chat_owns_delegated_conflict(&state.persistent.proposals, &proposal.chat_id)
        }) else {
            return Ok(ProposalIntegrationProgress::NotNeeded);
        };
        if !shared.admit_transaction_locked(&mut state)? {
            drop(state);
            shared.changed.notify_all();
            return Ok(ProposalIntegrationProgress::Halted);
        }
        state.persistent.proposals[index].status = ProposalStatus::Integrating;
        let proposal = state.persistent.proposals[index].clone();
        let phase_changed = shared.set_phase_locked(
            &mut state,
            ManagerPhase::PreparingProposal {
                proposal_id: proposal.proposal_id.clone(),
            },
        )?;
        shared.record_event_locked(
            &mut state,
            ManagerEventKind::ProposalStatusChanged {
                proposal_id: proposal.proposal_id.clone(),
                status: ProposalStatus::Integrating,
            },
        )?;
        (proposal, phase_changed)
    };
    let _ = phase_changed;
    shared.changed.notify_all();
    let integration_oid = {
        let state = shared.lock_state()?;
        state
            .persistent
            .integration
            .oid
            .clone()
            .ok_or_else(|| anyhow!("integration OID is missing"))?
    };
    let exact_commit = normalize_commit_oid(&shared.paths.repository_root, &proposal.commit_oid)?;
    let exact_base = normalize_commit_oid(&shared.paths.repository_root, &proposal.base_oid)?;
    if exact_commit != proposal.commit_oid || exact_base != proposal.base_oid {
        set_proposal_status(
            shared,
            &proposal.proposal_id,
            ProposalStatus::Blocked {
                reason: "proposal commit identity was not stored in canonical Git form".to_owned(),
            },
        )?;
        return Ok(ProposalIntegrationProgress::Progressed);
    }
    if let Eligibility::Ineligible(reason) = classify_chat_range_within_class(
        &shared.paths.repository_root,
        &proposal.base_oid,
        &proposal.commit_oid,
        "queued proposal",
        !proposal.hot_reloadable && !proposal.documentation_only,
    )? {
        set_proposal_status(
            shared,
            &proposal.proposal_id,
            ProposalStatus::Blocked { reason },
        )?;
        return Ok(ProposalIntegrationProgress::Progressed);
    }
    let seeddesk_contained = is_ancestor(
        &shared.paths.repository_root,
        &proposal.commit_oid,
        &integration_oid,
    )?;
    if seeddesk_contained && proposal.repositories.is_empty() {
        let canonical_base = shared
            .lock_state()?
            .persistent
            .canonical
            .integration_base_oid
            .clone()
            .ok_or_else(|| anyhow!("integration base is missing"))?;
        let status = if is_ancestor(
            &shared.paths.repository_root,
            &proposal.commit_oid,
            &canonical_base,
        )? {
            ProposalStatus::Landed {
                canonical_oid: canonical_base,
            }
        } else {
            ProposalStatus::Integrated { integration_oid }
        };
        set_proposal_status(shared, &proposal.proposal_id, status)?;
        return Ok(ProposalIntegrationProgress::Progressed);
    }
    if !seeddesk_contained
        && !is_ancestor(
            &shared.paths.repository_root,
            &proposal.base_oid,
            &proposal.commit_oid,
        )?
    {
        set_proposal_status(
            shared,
            &proposal.proposal_id,
            ProposalStatus::Blocked {
                reason: "proposal base is no longer an ancestor of its exact commit".to_owned(),
            },
        )?;
        return Ok(ProposalIntegrationProgress::Progressed);
    }
    shared.set_phase(ManagerPhase::MergingProposal {
        proposal_id: proposal.proposal_id.clone(),
        into_oid: integration_oid.clone(),
    })?;
    let operation_id = Uuid::new_v4().to_string();
    shared.record_event(ManagerEventKind::GitOperationStarted {
        operation_id: operation_id.clone(),
        operation: GitOperationKind::MergeProposal,
        before_oid: integration_oid.clone(),
        target_oid: proposal.commit_oid.clone(),
    })?;

    let _git_guard = shared
        .git_operation
        .lock()
        .map_err(|_| anyhow!("merge-manager Git lock was poisoned"))?;
    let resulting_oid = if seeddesk_contained {
        // The proposal's SeedDesk commit is already in the integration — an
        // app-only chat names the canonical commit it gated against — so only
        // its repositories are merged.
        integration_oid.clone()
    } else {
        match merge_proposal_into_scratch(shared, &proposal, &integration_oid, &operation_id)? {
            ScratchMerge::Merged(resulting_oid) => resulting_oid,
            ScratchMerge::Delegated => return Ok(ProposalIntegrationProgress::Progressed),
            ScratchMerge::Stopped => return Ok(ProposalIntegrationProgress::Halted),
        }
    };
    let canonical_base = shared
        .lock_state()?
        .persistent
        .canonical
        .integration_base_oid
        .clone()
        .ok_or_else(|| anyhow!("integration base is missing"))?;
    // Two changes that are each allowed can combine into one nobody approved,
    // so the result is classified before anything records it.
    if resulting_oid != integration_oid {
        let refusal = match require_range_within_class(
            &shared.paths.repository_root,
            &canonical_base,
            &resulting_oid,
            "merged proposal result",
            batch_allowance(shared)?,
        ) {
            Ok(_) if proposal.documentation_only => beyond_approved_markdown(
                &shared.paths.repository_root,
                &integration_oid,
                &resulting_oid,
                "merged proposal result",
            )?,
            Ok(_) => None,
            Err(error) => Some(class_refusal(error)?),
        };
        if let Some(refusal) = refusal {
            return stop_refused_merge_locked(
                shared,
                &proposal.proposal_id,
                &canonical_base,
                &integration_oid,
                &refusal,
            );
        }
    }
    // Merges each proposal asset repository into its own integration before recording anything. A
    // conflict in any repository leaves SeedDesk's and every repository's recorded integration
    // untouched.
    let repositories = match merge_proposal_repositories(shared, &proposal) {
        Ok(repositories) => repositories,
        Err(error) => {
            if resulting_oid != integration_oid {
                reset_scratch_to_locked(shared, &integration_oid)?;
            }
            set_proposal_status(shared, &proposal.proposal_id, ProposalStatus::Queued)?;
            wait_for_retryable_operation(
                shared,
                RetryableOperationKind::IntegrateProposal,
                Some(&proposal.proposal_id),
                &integration_oid,
                &format!("the proposal's asset repository work could not be merged: {error:#}"),
            )?;
            return Ok(ProposalIntegrationProgress::Halted);
        }
    };
    let merged = match repositories {
        ProposalRepositoriesMerge::Conflict { repository, before } => {
            let delegated = delegated_repository_commits(&before, &proposal);
            record_repository_integrations(shared, before)?;
            shared.record_event(ManagerEventKind::Diagnostic {
                message: format!(
                    "Proposal {} conflicted in the asset repository {repository}",
                    proposal.proposal_id
                ),
            })?;
            delegate_proposal_conflict_locked(
                shared,
                &operation_id,
                &proposal.proposal_id,
                &integration_oid,
                delegated,
            )?;
            return Ok(ProposalIntegrationProgress::Progressed);
        }
        ProposalRepositoriesMerge::Refused { refusal, before } => {
            record_repository_integrations(shared, before)?;
            return stop_refused_merge_locked(
                shared,
                &proposal.proposal_id,
                &canonical_base,
                &integration_oid,
                &refusal,
            );
        }
        ProposalRepositoriesMerge::Merged(merged) => merged,
    };
    let repositories_changed = {
        let state = shared.lock_state()?;
        merged.iter().any(|integration| {
            repository_integration(&state.persistent, &integration.name)
                .is_none_or(|recorded| recorded.oid != integration.oid)
        })
    };
    if resulting_oid == integration_oid && !repositories_changed {
        record_repository_integrations(shared, merged)?;
        let status = if is_ancestor(
            &shared.paths.repository_root,
            &proposal.commit_oid,
            &canonical_base,
        )? && proposal_repositories_landed(shared, &proposal)?
        {
            ProposalStatus::Landed {
                canonical_oid: canonical_base,
            }
        } else {
            ProposalStatus::Integrated { integration_oid }
        };
        set_proposal_status(shared, &proposal.proposal_id, status)?;
        return Ok(ProposalIntegrationProgress::Progressed);
    }
    if resulting_oid != integration_oid {
        update_integration_reference(shared, &resulting_oid)?;
    }
    record_repository_integrations(shared, merged)?;
    {
        let mut state = shared.lock_state()?;
        state.persistent.integration.oid = Some(resulting_oid.clone());
        invalidate_integration_validation(&mut state.persistent);
        reset_validation_failures(&mut state.persistent);
        clear_dependency_approval_locked(shared, &mut state)?;
        shared.persist_locked(&state)?;
    }
    set_proposal_status(
        shared,
        &proposal.proposal_id,
        ProposalStatus::Integrated {
            integration_oid: resulting_oid.clone(),
        },
    )?;
    shared.record_event(ManagerEventKind::GitOperationFinished {
        operation_id,
        resulting_oid,
    })?;
    Ok(ProposalIntegrationProgress::Progressed)
}

/// Reverts scratch to `before_oid` when a merged result is refused (caller holds `git_operation`;
/// crash recovery reaches the same result). Stops the proposal and continues the queue, unless
/// integration was already refused—then the proposal re-queues and the manager halts for a person
/// instead of failing every queued proposal.
pub(super) fn stop_refused_merge_locked(
    shared: &Shared,
    proposal_id: &str,
    canonical_base: &str,
    before_oid: &str,
    refusal: &ClassRefusal,
) -> Result<ProposalIntegrationProgress> {
    let already_refused = match require_range_within_class(
        &shared.paths.repository_root,
        canonical_base,
        before_oid,
        "integration before this merge",
        batch_allowance(shared)?,
    ) {
        Ok(_) => None,
        Err(error) => Some(class_refusal(error)?),
    };
    reset_scratch_to_locked(shared, before_oid)?;
    if let Some(refusal) = already_refused {
        set_proposal_status(shared, proposal_id, ProposalStatus::Queued)?;
        shared.block(
            format!(
                "work that is merged but not landed {}",
                refusal.explanation()
            ),
            format!(
                "inspect the merged work in the manager worktree at {}, then resume",
                shared.paths.scratch_worktree.display()
            ),
        )?;
        return Ok(ProposalIntegrationProgress::Halted);
    }
    let status = ProposalStatus::Blocked {
        reason: bounded(&format!(
            "Combined with the work it would join, this change {}. Nothing of it was merged, and other merges continue. Ask its chat to merge the current SeedDesk into its branch, run make check on the new commit and offer it again",
            refusal.explanation()
        )),
    };
    {
        let mut state = shared.lock_state()?;
        find_proposal_mut(&mut state.persistent.proposals, proposal_id)?.status = status.clone();
        let _ = shared.set_phase_locked(&mut state, ManagerPhase::Idle)?;
        shared.record_event_locked(
            &mut state,
            ManagerEventKind::ProposalStatusChanged {
                proposal_id: proposal_id.to_owned(),
                status,
            },
        )?;
        shared.record_event_locked(
            &mut state,
            ManagerEventKind::Diagnostic {
                message: bounded(&format!(
                    "Proposal {proposal_id} was stopped and its merge undone at {before_oid}: {refusal}; the integration queue remains available"
                )),
            },
        )?;
    }
    shared.changed.notify_all();
    Ok(ProposalIntegrationProgress::Progressed)
}

enum ScratchMerge {
    /// The merge result, which nothing has recorded yet.
    Merged(String),
    /// The merge conflicted and was handed to the proposal's chat.
    Delegated,
    /// It stopped in a way that is retried or blocks the manager, which is
    /// already recorded.
    Stopped,
}

/// Merge `proposal`'s SeedDesk commit into the scratch checkout at
/// `integration_oid`. The caller holds `git_operation`.
fn merge_proposal_into_scratch(
    shared: &Shared,
    proposal: &ProposalRecord,
    integration_oid: &str,
    operation_id: &str,
) -> Result<ScratchMerge> {
    let merge_message = synthesized_merge_commit_message(
        &shared.paths.scratch_worktree,
        integration_oid,
        &proposal.commit_oid,
        MergeCommitSource::Proposal,
    );
    let history = start_merge_record(
        shared,
        integration_oid,
        &proposal.commit_oid,
        Some(proposal),
    );
    let output = run_git_with_environment(
        &shared.paths.scratch_worktree,
        [
            "merge",
            "--ff",
            "--no-autostash",
            "--no-progress",
            "--no-edit",
            "-m",
            &merge_message,
            &proposal.commit_oid,
        ],
        [
            ("GIT_EDITOR", "true"),
            ("GIT_AUTHOR_NAME", "SeedDesk Merge Manager"),
            ("GIT_AUTHOR_EMAIL", "merge-manager@seeddesk.invalid"),
        ],
    )?;
    finish_merge_record(shared, history, output.status.success());
    if !output.status.success() {
        if operation_in_progress(
            &shared.paths.scratch_worktree,
            GitOperationKind::MergeProposal,
        )? {
            if merge_has_unmerged_entries(&shared.paths.scratch_worktree)? {
                let delegated = delegated_repository_commits(
                    &shared.lock_state()?.persistent.integration.repositories,
                    proposal,
                );
                delegate_proposal_conflict_locked(
                    shared,
                    operation_id,
                    &proposal.proposal_id,
                    integration_oid,
                    delegated,
                )?;
                return Ok(ScratchMerge::Delegated);
            }
            shared.record_event(ManagerEventKind::Waiting {
                reason: bounded(&format!(
                    "proposal merge stopped without conflicts: {}; retaining the exact merge transaction and retrying automatically",
                    summarize_git_output(&output)
                )),
            })?;
            return Ok(ScratchMerge::Stopped);
        }
        let detail = format!(
            "proposal merge failed without leaving a merge to resolve: {}",
            summarize_git_output(&output)
        );
        let head = git_stdout(&shared.paths.scratch_worktree, ["rev-parse", "HEAD"])?;
        let clean = worktree_is_clean(&shared.paths.scratch_worktree)?;
        if head == integration_oid && clean {
            set_proposal_status(shared, &proposal.proposal_id, ProposalStatus::Queued)?;
            wait_for_retryable_operation(
                shared,
                RetryableOperationKind::IntegrateProposal,
                Some(&proposal.proposal_id),
                integration_oid,
                &detail,
            )?;
        } else {
            let reason = format!(
                "{detail}; manager scratch is now at {head} (clean={clean}), expected exact clean {integration_oid}"
            );
            set_proposal_status(
                shared,
                &proposal.proposal_id,
                ProposalStatus::Blocked {
                    reason: reason.clone(),
                },
            )?;
            shared.block(
                reason,
                format!(
                    "inspect the manager worktree at {} before explicitly resuming",
                    shared.paths.scratch_worktree.display()
                ),
            )?;
        }
        return Ok(ScratchMerge::Stopped);
    }
    let resulting_oid = git_stdout(&shared.paths.scratch_worktree, ["rev-parse", "HEAD"])?;
    if !is_ancestor(
        &shared.paths.repository_root,
        integration_oid,
        &resulting_oid,
    )? || !is_ancestor(
        &shared.paths.repository_root,
        &proposal.commit_oid,
        &resulting_oid,
    )? {
        bail!(
            "proposal merge result {resulting_oid} does not contain both integration {integration_oid} and proposal {}",
            proposal.commit_oid
        );
    }
    Ok(ScratchMerge::Merged(resulting_oid))
}

pub(super) fn durable_approval_error(proposal: &ProposalRecord) -> Option<String> {
    if proposal.documentation_only {
        if proposal.hot_reloadable {
            return Some(
                "Markdown-only proposal is also marked previewable, which is impossible".to_owned(),
            );
        }
        if proposal.approval_candidate_id.is_some() || proposal.approval_activation_token.is_some()
        {
            return Some(
                "Markdown-only proposal unexpectedly carries preview approval evidence".to_owned(),
            );
        }
        if proposal.approved_unix_ms.is_none() {
            return Some("Markdown-only proposal was never explicitly approved".to_owned());
        }
        return None;
    }
    if !proposal.hot_reloadable {
        // Stable-boundary proposals have no preview and carry only commit-bound merge-untested
        // approval; preview evidence here means the record was not written by the stable approval
        // action.
        if proposal.approval_candidate_id.is_some() || proposal.approval_activation_token.is_some()
        {
            return Some(
                "stable-boundary proposal unexpectedly carries preview approval evidence"
                    .to_owned(),
            );
        }
        if proposal.approved_unix_ms.is_none() {
            return Some(
                "stable-boundary proposal was never explicitly approved to merge untested"
                    .to_owned(),
            );
        }
        return None;
    }
    if proposal.approved_unreviewed {
        // Previewable proposal approved without preview activation (proposing session could not
        // activate it); preview evidence alongside `approved_unreviewed` means two different
        // approvals wrote the same record.
        if proposal.approval_candidate_id.is_some() || proposal.approval_activation_token.is_some()
        {
            return Some(
                "proposal approved without a preview unexpectedly carries preview approval evidence"
                    .to_owned(),
            );
        }
        if proposal.approved_unix_ms.is_none() {
            return Some(
                "proposal marked as approved without a preview was never explicitly approved"
                    .to_owned(),
            );
        }
        return None;
    }
    match (
        proposal.approval_candidate_id.as_deref(),
        proposal.approval_activation_token.as_deref(),
    ) {
        (Some(candidate_id), Some(token)) => validate_content_id(candidate_id)
            .and_then(|()| validate_activation_token(token))
            .err()
            .map(|error| format!("invalid durable preview approval evidence: {error:#}")),
        (None, None) => Some("proposal has no durable preview approval evidence".to_owned()),
        _ => Some("proposal has incomplete durable preview approval evidence".to_owned()),
    }
}

/// Hands a conflict to a repair chat (caller holds `git_operation`). Abandons the manager's stopped
/// operation and proves scratch is cleanly back at `before_oid` before publishing, so the chat
/// merges `target_oid` on its own branch and the manager's checkout never holds half-resolved work.
pub(super) fn register_conflict(
    shared: &Shared,
    operation_id: &str,
    operation: GitOperationKind,
    proposal_id: Option<&str>,
    before_oid: &str,
    target_oid: &str,
) -> Result<()> {
    abort_operation_if_present(&shared.paths.scratch_worktree, operation)?;
    reset_scratch_to_locked(shared, before_oid)?;
    let proposal_status = proposal_id.map(|proposal_id| {
        (
            proposal_id.to_owned(),
            ProposalStatus::AwaitingConflictRepair {
                operation_id: operation_id.to_owned(),
            },
        )
    });
    {
        let mut state = shared.lock_state()?;
        let protected = state.persistent.stable_repair_authorization.clone();
        make_repair_room(
            &shared.paths.archive_path,
            &mut state.persistent.repairs,
            protected.as_deref(),
        )?;
        let (backend, model) = proposal_id
            .and_then(|proposal_id| {
                state
                    .persistent
                    .proposals
                    .iter()
                    .find(|proposal| proposal.proposal_id == proposal_id)
                    .map(|proposal| (proposal.backend, proposal.model))
            })
            .or_else(|| {
                state
                    .persistent
                    .proposals
                    .iter()
                    .rev()
                    .find(|proposal| matches!(proposal.status, ProposalStatus::Integrated { .. }))
                    .map(|proposal| (proposal.backend, proposal.model))
            })
            .ok_or_else(|| anyhow!("conflict has no owning proposal model"))?;
        // The chat may have to change an app the gate builds as well; it
        // starts on the integrated work in each repository holding some.
        let repositories = integrated_repair_repositories(&state.persistent);
        state.persistent.repairs.push(RepairRecord {
            repositories,
            operation_id: operation_id.to_owned(),
            operation,
            proposal_id: proposal_id.map(ToOwned::to_owned),
            backend,
            model,
            exhausted_terminal_models: Vec::new(),
            unknown_usage_terminal_failures: Vec::new(),
            clean_validation_retry: false,
            before_oid: before_oid.to_owned(),
            target_oid: target_oid.to_owned(),
            resulting_oid: None,
            status: RepairStatus::AwaitingEdits,
            attempt: 0,
            returned_results: 0,
            failure: None,
            created_unix_ms: unix_millis(),
            repair_chat: None,
            instruction_id: None,
            notice: None,
        });
        if let Some((proposal_id, status)) = &proposal_status {
            find_proposal_mut(&mut state.persistent.proposals, proposal_id)?.status =
                status.clone();
        }
        set_repair_chat_phase_locked(shared, &mut state, operation_id)?;
        if let Some((proposal_id, status)) = proposal_status {
            shared.record_event_locked(
                &mut state,
                ManagerEventKind::ProposalStatusChanged {
                    proposal_id,
                    status,
                },
            )?;
        }
    };
    shared.changed.notify_all();
    Ok(())
}

pub(super) fn set_proposal_status(
    shared: &Shared,
    proposal_id: &str,
    status: ProposalStatus,
) -> Result<()> {
    {
        let mut state = shared.lock_state()?;
        find_proposal_mut(&mut state.persistent.proposals, proposal_id)?.status = status.clone();
        shared.record_event_locked(
            &mut state,
            ManagerEventKind::ProposalStatusChanged {
                proposal_id: proposal_id.to_owned(),
                status,
            },
        )?;
    }
    shared.changed.notify_all();
    Ok(())
}

// Recording is observational and must never decide whether integration proceeds.
fn start_merge_record(
    shared: &Shared,
    before: &str,
    incoming: &str,
    proposal: Option<&ProposalRecord>,
) -> Option<seeddesk_workflow::merge_history::Attempt> {
    let git = MergeHistoryGit(&shared.paths.scratch_worktree);
    let chat = proposal
        .and_then(|p| p.chat_id.strip_prefix("mutator/"))
        .and_then(|rest| rest.split('/').next());
    match seeddesk_workflow::merge_history::start(
        &git,
        &shared.paths.shared_state_directory,
        seeddesk_workflow::merge_history::Merge {
            source: if proposal.is_some() {
                seeddesk_workflow::merge_history::Source::Proposal
            } else {
                seeddesk_workflow::merge_history::Source::Canonical
            },
            chat,
            proposal: proposal.map(|p| p.proposal_id.as_str()),
            before,
            incoming,
        },
    ) {
        Ok(attempt) => Some(attempt),
        Err(error) => {
            eprintln!("merge-manager could not record merge inputs: {error:#}");
            None
        }
    }
}

fn finish_merge_record(
    shared: &Shared,
    attempt: Option<seeddesk_workflow::merge_history::Attempt>,
    success: bool,
) {
    if let Some(attempt) = attempt {
        let git = MergeHistoryGit(&shared.paths.scratch_worktree);
        if let Err(error) = attempt.finish(&git, success) {
            eprintln!("merge-manager could not record merge outcome: {error:#}");
        }
    }
}

struct MergeHistoryGit<'a>(&'a Path);

impl seeddesk_workflow::chat_range::GitReads for MergeHistoryGit<'_> {
    fn read(&self, arguments: &[&str]) -> Result<seeddesk_workflow::chat_range::GitAnswer> {
        let output = run_git_raw(self.0, arguments, MAX_GIT_OUTPUT_BYTES)?;
        Ok(seeddesk_workflow::chat_range::GitAnswer {
            code: output.status.code(),
            stdout: output.stdout,
        })
    }
}
