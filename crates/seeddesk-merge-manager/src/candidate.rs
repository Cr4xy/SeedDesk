use super::*;

pub(super) fn validate_content_id(candidate_id: &str) -> Result<()> {
    if candidate_id.len() != 64
        || !candidate_id
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        bail!("candidate ID must be an exact lowercase SHA-256 content identity");
    }
    Ok(())
}

pub(super) fn validate_activation_token(token: &str) -> Result<()> {
    let parsed = Uuid::parse_str(token).context("activation token is not an opaque UUID")?;
    if parsed.to_string() != token {
        bail!("activation token is not in canonical lowercase UUID form");
    }
    Ok(())
}

pub(super) fn confirm_active_preview(
    shared: &Shared,
    candidate_id: &str,
    activation_token: &str,
    expected_build_ids: &[String],
) -> Result<()> {
    validate_content_id(candidate_id)?;
    validate_activation_token(activation_token)?;
    for build_id in expected_build_ids {
        validate_commit_oid_syntax(build_id)?;
    }
    let controller = match harness_controller() {
        Some(controller) => controller,
        None => trusted_controller()?,
    };
    let output = run_managed_command(
        shared,
        &shared.paths.scratch_worktree,
        &controller,
        [
            OsString::from("confirm-active"),
            OsString::from("--candidate-id"),
            OsString::from(candidate_id),
            OsString::from("--activation-token"),
            OsString::from(activation_token),
        ],
        "confirm-active controller command",
    )?;
    if !output.status.success() {
        bail!(
            "confirm active preview {candidate_id}: {}",
            summarize_git_output(&output)
        );
    }
    validate_active_confirmation(
        &output.stdout,
        candidate_id,
        activation_token,
        expected_build_ids,
    )
}

/// Names the controller a daemon under a headless test's clock asks whether
/// a preview is still active. The Mutator's headless harness sets it by this
/// name, beside the gate it names in `SEEDDESK_HARNESS_MERGE_MANAGER_GATE`.
#[cfg(feature = "harness-clock")]
const HARNESS_CONTROLLER_VARIABLE: &str = "SEEDDESK_HARNESS_MERGE_MANAGER_CONTROLLER";

/// Broker stand-in controller (the same one chat hosts preview through) for sealed headless tests
/// lacking a privileged controller; gated on the harness-clock feature and SEEDDESK_HARNESS_CLOCK
/// so normal daemons always query the installed controller.
#[cfg(feature = "harness-clock")]
fn harness_controller() -> Option<PathBuf> {
    env::var_os(seeddesk_core::clock::HARNESS_CLOCK_VARIABLE)?;
    Some(PathBuf::from(env::var_os(HARNESS_CONTROLLER_VARIABLE)?))
}

#[cfg(not(feature = "harness-clock"))]
fn harness_controller() -> Option<PathBuf> {
    None
}

pub(super) fn validate_active_confirmation(
    output: &str,
    expected_candidate_id: &str,
    expected_activation_token: &str,
    expected_build_ids: &[String],
) -> Result<()> {
    let response: ActiveConfirmationResponse =
        serde_json::from_str(output.trim()).context("decode confirm-active controller response")?;
    match response {
        ActiveConfirmationResponse::Confirmed {
            version,
            candidate_id,
            build_id,
            activation_token,
        } if version == GENERATION_CONTROL_VERSION
            && candidate_id == expected_candidate_id
            && expected_build_ids.contains(&build_id)
            && activation_token == expected_activation_token =>
        {
            Ok(())
        }
        ActiveConfirmationResponse::Confirmed { version, .. } => {
            bail!(
                "confirm-active returned mismatched candidate, build, activation identity, or protocol version {version}"
            )
        }
        ActiveConfirmationResponse::Rejected { version, reason }
            if version == GENERATION_CONTROL_VERSION =>
        {
            bail!("broker rejected active-generation confirmation: {reason}")
        }
        ActiveConfirmationResponse::Rejected { version, .. } => {
            bail!("broker returned unsupported generation-control version {version}")
        }
        ActiveConfirmationResponse::Activated {
            version,
            candidate_id,
            build_id,
            activation_token,
        } => {
            drop(activation_token);
            bail!(
                "confirm-active returned activation response version {version} for candidate {candidate_id} build {build_id}"
            )
        }
    }
}

pub(super) fn trusted_controller() -> Result<PathBuf> {
    let path = seeddesk_core::locations::RuntimeLocations::from_session_or_host()?
        .resolve(TRUSTED_CONTROLLER_PATH);
    verify_installed_runtime_executable(&path, "trusted controller")?;
    Ok(path)
}

pub(super) fn verify_installed_runtime_executable(path: &Path, label: &str) -> Result<()> {
    seeddesk_core::runtime_trust::verify_entry(
        &seeddesk_core::locations::RuntimeLocations::from_session_or_host()?,
        path,
        seeddesk_core::runtime_trust::RuntimeEntry::Executable,
    )
    .with_context(|| format!("verify installed {label}"))
}

pub(super) fn try_lock_canonical_operation(
    shared: &Shared,
    purpose: CrossProcessLockPurpose,
) -> Result<Option<HeldFlock>> {
    if let Some(parent) = shared.paths.canonical_operation_lock_path.parent() {
        fs::create_dir_all(parent)?;
    }
    #[allow(clippy::disallowed_methods)]
    // host-open: the canonical operation lock in the shared state, opened read-write, which never waits on a pipe
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(&shared.paths.canonical_operation_lock_path)?;
    match HeldFlock::acquire(file, LockMode::Exclusive, true, purpose)
        .context("lock canonical source operation")?
    {
        Ok(lock) => {
            clear_lock_provenance_at(&shared.paths.canonical_operation_lock_path)
                .context("clear retired canonical-operation holder records")?;
            publish_lock_context(
                lock.file(),
                purpose,
                LockMode::Exclusive,
                LockProvenance::ExclusiveAcquisition,
            )
            .context("publish canonical operation acquisition")?;
            Ok(Some(lock))
        }
        Err((_, LockAttempt::Interrupted)) => Err(io::Error::from(io::ErrorKind::Interrupted))
            .context("lock canonical source operation"),
        Err((_, _contended)) => {
            shared
                .canonical_lock_contended
                .store(true, Ordering::Release);
            eprintln!(
                "canonical operation contention: {}",
                canonical_operation_contention_detail(shared, purpose)
            );
            Ok(None)
        }
    }
}

pub(super) fn canonical_operation_contention_detail(
    shared: &Shared,
    purpose: CrossProcessLockPurpose,
) -> String {
    let mut contexts = read_lock_context_at(&shared.paths.canonical_operation_lock_path)
        .ok()
        .flatten()
        .into_iter()
        .collect::<Vec<_>>();
    contexts.extend(
        read_lock_provenance_at(&shared.paths.canonical_operation_lock_path).unwrap_or_default(),
    );
    let published = contexts
        .iter()
        .take(8)
        .map(|context| context.describe())
        .collect::<Vec<_>>()
        .join("; ");
    if published.is_empty() {
        format!(
            "requested purpose={}; published acquisition context is unavailable",
            purpose.as_str()
        )
    } else {
        format!(
            "requested purpose={}; published acquisitions: {published}",
            purpose.as_str()
        )
    }
}

pub(super) fn require_real_directory(path: &Path, label: &str) -> Result<()> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("inspect {label} {}", path.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        bail!("{label} {} must be a real directory", path.display());
    }
    Ok(())
}

pub(super) fn require_real_subdirectory(
    root: &Path,
    relative: &Path,
    label: &str,
) -> Result<PathBuf> {
    require_real_directory(root, "trusted directory root")?;
    let mut current = root.to_path_buf();
    for component in relative.components() {
        let std::path::Component::Normal(component) = component else {
            bail!("{label} relative path must contain only normal components");
        };
        current.push(component);
        require_real_directory(&current, label)?;
    }
    Ok(current)
}

pub(super) fn create_or_verify_real_directory(path: &Path, label: &str) -> Result<()> {
    match fs::create_dir(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(error).with_context(|| format!("create {label} {}", path.display()));
        }
    }
    require_real_directory(path, label)
}

pub(super) fn create_or_verify_real_subdirectory(
    root: &Path,
    relative: &Path,
    label: &str,
) -> Result<PathBuf> {
    require_real_directory(root, "trusted directory root")?;
    let mut current = root.to_path_buf();
    for component in relative.components() {
        let std::path::Component::Normal(component) = component else {
            bail!("{label} relative path must contain only normal components");
        };
        current.push(component);
        create_or_verify_real_directory(&current, label)?;
    }
    Ok(current)
}

pub(super) fn real_directory_is_present(path: &Path, label: &str) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            bail!("{label} {} must be a real directory", path.display())
        }
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("inspect {label} {}", path.display())),
    }
}

pub(super) fn require_owned_real_directory(path: &Path, label: &str) -> Result<()> {
    require_real_directory(path, label)?;
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("inspect {label} ownership at {}", path.display()))?;
    let effective_uid = unsafe { libc::geteuid() };
    if metadata.uid() != effective_uid {
        bail!(
            "{label} {} must be owned by uid {effective_uid}",
            path.display()
        );
    }
    Ok(())
}

pub(super) fn valid_generation_artifact_name(name: &str) -> bool {
    name.len() <= 64
        && name
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_alphanumeric())
        && name
            .bytes()
            .last()
            .is_some_and(|byte| byte.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

pub(super) fn invalidate_validation_for_artifact_rebuild(
    shared: &Shared,
    oid: &str,
    reason: &str,
) -> Result<()> {
    let phase_changed = {
        let mut state = shared.lock_state()?;
        if state.persistent.integration.oid.as_deref() != Some(oid)
            || state.persistent.integration.validated_oid.as_deref() != Some(oid)
            || state
                .persistent
                .integration
                .pending_publication_oid
                .as_deref()
                .is_some_and(|pending| pending != oid)
        {
            bail!("integration identity changed while invalidating stale build artifacts");
        }
        state.persistent.integration.validated_oid = None;
        state.persistent.integration.validation = None;
        state.persistent.integration.prepared_candidate_id = None;
        if state
            .persistent
            .integration
            .pending_publication_oid
            .is_none()
        {
            state.persistent.integration.expected_canonical_candidate_id = None;
        }
        shared.set_phase_locked(&mut state, ManagerPhase::Idle)?
    };
    if phase_changed {
        shared.changed.notify_all();
    }
    shared.record_event(ManagerEventKind::Diagnostic {
        message: bounded(&format!(
            "{reason}; invalidated cached validation so the exact commit {oid} will rebuild and retest"
        )),
    })?;
    Ok(())
}
