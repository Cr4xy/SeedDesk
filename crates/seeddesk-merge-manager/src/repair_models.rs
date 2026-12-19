use super::*;
use seeddesk_workflow::provider_usage::ProviderCapacity;
use seeddesk_workflow::repair_model_choice::{RepairCandidates, RepairModelSelection};

pub(super) fn record_model_once(models: &mut Vec<RepairModel>, model: RepairModel) {
    if !models.contains(&model) {
        models.push(model);
    }
}

/// What a person reads when the providers they chose cannot be read: the
/// repair stops rather than guessing which providers it may use.
pub(super) const PROVIDER_SETTINGS_RECOVERY: &str =
    "Open Mutator Settings → Providers and save your provider choices again, then retry the repair.";

/// The providers the person enabled in Mutator Settings → Providers, read
/// immediately before a repair model is chosen or launched.
pub(super) fn enabled_providers(shared: &Shared) -> Result<Vec<RepairBackend>> {
    seeddesk_workflow::merge_manager_protocol::enabled_repair_providers(
        &shared.paths.shared_state_directory,
    )
    .context("Could not read provider choices in Mutator Settings")
}

pub(super) fn read_usage_snapshot(paths: &ManagerPaths) -> Result<UsageSnapshot> {
    let path = paths
        .git_common_directory
        .join("seeddesk")
        .join(USAGE_STORE_DIRECTORY_NAME)
        .join(USAGE_SNAPSHOT_NAME);
    #[allow(clippy::disallowed_methods)]
    // host-open: opens with O_NONBLOCK and checks the descriptor, so it never waits
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(&path)
        .with_context(|| format!("open provider usage snapshot {}", path.display()))?;
    let opened = file.metadata()?;
    let named = fs::symlink_metadata(&path)?;
    let effective_uid = unsafe { libc::geteuid() };
    if !opened.is_file()
        || opened.uid() != effective_uid
        || opened.nlink() != 1
        || opened.len() > MAX_USAGE_SNAPSHOT_BYTES
        || !named.is_file()
        || named.file_type().is_symlink()
        || named.dev() != opened.dev()
        || named.ino() != opened.ino()
    {
        bail!("provider usage snapshot is not a bounded private owned regular file");
    }
    let mut bytes = Vec::new();
    bytes.try_reserve(usize::try_from(opened.len())?)?;
    Read::by_ref(&mut file)
        .take(MAX_USAGE_SNAPSHOT_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len())? != opened.len() {
        bail!("provider usage snapshot changed while it was read");
    }
    let snapshot: UsageSnapshot =
        serde_json::from_slice(&bytes).context("decode provider usage snapshot")?;
    if snapshot.schema != USAGE_SNAPSHOT_SCHEMA {
        bail!(
            "unsupported provider usage snapshot schema {} (expected {USAGE_SNAPSHOT_SCHEMA})",
            snapshot.schema
        );
    }
    Ok(snapshot)
}

pub(super) enum RepairLaunchPreparation {
    Ready,
    WaitingForCapacity,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RepairCapacityWait {
    pub(super) reason: String,
    pub(super) retry_not_before_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RepairModelOutcome {
    Model(RepairModel),
    Wait(RepairCapacityWait),
}

/// Selects the next model after from in picker order (or the first when unset); if none can run,
/// waits until the earliest known reset of the top enabled row or the ordinary retry interval
/// (whichever is sooner, or the retry interval if no provider is enabled).
pub(super) fn choose_repair_model(
    mut pick: fn(usize) -> usize,
    capacity: &RepairCapacity,
    enabled: &[RepairBackend],
    from: Option<RepairModel>,
    exhausted: &[RepairModel],
    unknown_failures: &[RepairModel],
) -> RepairModelOutcome {
    let is_enabled = |backend| enabled.contains(&backend);
    let model_capacity = |model| capacity.standing(model).capacity;
    let candidates = RepairCandidates {
        enabled: &is_enabled,
        capacity: &model_capacity,
        exhausted,
        unknown_failures,
    };
    let selection = match from {
        Some(from) => candidates.next_model(from, &mut pick),
        None => candidates.first_model(&mut pick),
    };
    match selection {
        RepairModelSelection::Model(model) => RepairModelOutcome::Model(model),
        RepairModelSelection::NoProviderEnabled => {
            let retry_not_before_unix_ms = capacity.retry_not_before(&[]);
            RepairModelOutcome::Wait(RepairCapacityWait {
                reason: no_provider_wait_reason(retry_not_before_unix_ms),
                retry_not_before_unix_ms,
            })
        }
        RepairModelSelection::CapacityUnavailable => {
            let models = candidates
                .top_row()
                .map(|(_, models)| models)
                .unwrap_or_default();
            let retry_not_before_unix_ms = capacity.retry_not_before(&models);
            RepairModelOutcome::Wait(RepairCapacityWait {
                reason: capacity_wait_reason_for(
                    capacity,
                    &models,
                    unknown_failures,
                    retry_not_before_unix_ms,
                ),
                retry_not_before_unix_ms,
            })
        }
    }
}

pub(super) fn current_repair_capacity(shared: &Shared) -> Result<RepairCapacity> {
    Ok(RepairCapacity::read(&shared.paths, unix_millis()))
}

pub(super) fn set_repair_capacity_wait_locked(
    shared: &Shared,
    state: &mut RuntimeState,
    operation_id: &str,
    wait: RepairCapacityWait,
) -> Result<()> {
    let RepairCapacityWait {
        reason,
        retry_not_before_unix_ms,
    } = wait;
    let _ = shared.set_phase_locked(
        state,
        ManagerPhase::WaitingForRepairCapacity {
            operation_id: operation_id.to_owned(),
            retry_not_before_unix_ms,
            reason: reason.clone(),
        },
    )?;
    shared.record_event_locked(
        state,
        ManagerEventKind::RepairCapacityUnavailable {
            operation_id: operation_id.to_owned(),
            retry_not_before_unix_ms,
            reason,
        },
    )?;
    Ok(())
}

/// Pre-publish check: keeps the model if offered, provider-enabled, and runnable; advances
/// disabled, exhausted, retired, or unset models up the picker without counting a failure. Models
/// with unknown usage readings are deliberately attempted.
pub(super) fn prepare_repair_model_for_launch(
    shared: &Shared,
    operation_id: &str,
) -> Result<RepairLaunchPreparation> {
    prepare_repair_model_with_capacity(shared, operation_id, current_repair_capacity(shared)?)
}

pub(super) fn prepare_repair_model_with_capacity(
    shared: &Shared,
    operation_id: &str,
    capacity: RepairCapacity,
) -> Result<RepairLaunchPreparation> {
    let enabled = enabled_providers(shared)?;
    let mut state = shared.lock_state()?;
    let repair = find_repair_mut(&mut state.persistent.repairs, operation_id)?;
    if repair.status != RepairStatus::AwaitingEdits {
        bail!("automatic repair is not in an editable state");
    }
    let current = repair.model;
    let used_up = current != RepairModel::LegacyUnspecified
        && capacity.standing(current).capacity == ProviderCapacity::Unavailable;
    let provider_enabled = current
        .backend()
        .is_some_and(|backend| enabled.contains(&backend));
    let offered = current.picker_row().is_some();
    if offered
        && provider_enabled
        && !used_up
        && !repair.exhausted_terminal_models.contains(&current)
    {
        if current.backend().map(RecordedRepairBackend::from_active) != Some(repair.backend) {
            bail!("durable repair model and backend disagree");
        }
        return Ok(RepairLaunchPreparation::Ready);
    }
    if used_up {
        record_model_once(&mut repair.exhausted_terminal_models, current);
    }
    let reason = if current == RepairModel::LegacyUnspecified {
        "legacy repair did not record an exact model".to_owned()
    } else if !offered {
        format!("{} is no longer offered", current.label())
    } else if let Some(backend) = current.backend().filter(|_| !provider_enabled) {
        format!("{} is disabled in Mutator Settings", backend.label())
    } else {
        "no account can run the model now".to_owned()
    };
    let exhausted = repair.exhausted_terminal_models.clone();
    let unknown_failures = repair.unknown_usage_terminal_failures.clone();
    match choose_repair_model(
        shared.pick_repair_model,
        &capacity,
        &enabled,
        Some(current),
        &exhausted,
        &unknown_failures,
    ) {
        RepairModelOutcome::Wait(wait) => {
            set_repair_capacity_wait_locked(shared, &mut state, operation_id, wait)?;
            drop(state);
            shared.changed.notify_all();
            Ok(RepairLaunchPreparation::WaitingForCapacity)
        }
        RepairModelOutcome::Model(next) => {
            move_repair_model_locked(shared, &mut state, operation_id, current, next, &reason)?;
            drop(state);
            shared.changed.notify_all();
            Ok(RepairLaunchPreparation::Ready)
        }
    }
}

fn move_repair_model_locked(
    shared: &Shared,
    state: &mut RuntimeState,
    operation_id: &str,
    from: RepairModel,
    next: RepairModel,
    reason: &str,
) -> Result<()> {
    let backend = next
        .backend()
        .ok_or_else(|| anyhow!("selected repair model has no backend"))?;
    let repair = find_repair_mut(&mut state.persistent.repairs, operation_id)?;
    repair.model = next;
    repair.backend = RecordedRepairBackend::from_active(backend);
    set_repair_chat_phase_locked(shared, state, operation_id)?;
    shared.record_event_locked(
        state,
        ManagerEventKind::RepairModelEscalated {
            operation_id: operation_id.to_owned(),
            from,
            to: next,
            reason: bounded(reason),
        },
    )?;
    Ok(())
}

/// Record what a model's failure says about it: used up, or failed while
/// its usage could not be read, which the loop guard counts.
pub(super) fn record_failed_model(
    capacity: &RepairCapacity,
    model: RepairModel,
    exhausted: &mut Vec<RepairModel>,
    unknown_failures: &mut Vec<RepairModel>,
) {
    if model == RepairModel::LegacyUnspecified {
        return;
    }
    match capacity.standing(model).capacity {
        ProviderCapacity::Unavailable => record_model_once(exhausted, model),
        ProviderCapacity::Unknown => record_model_once(unknown_failures, model),
        ProviderCapacity::Credits | ProviderCapacity::Included(_) => {}
    }
}

/// Advances a stalled repair to the next model up the picker (or waits if none can run) within the
/// same chat; the new model receives its instruction on the next worker pass after launch checks.
pub(super) fn advance_repair_after_failure(
    shared: &Shared,
    operation_id: &str,
    failed_model: RepairModel,
    reason: &str,
) -> Result<bool> {
    let capacity = current_repair_capacity(shared)?;
    let enabled = enabled_providers(shared);
    let mut state = shared.lock_state()?;
    if !find_repair(&state.persistent.repairs, operation_id).is_ok_and(|repair| {
        repair.status == RepairStatus::AwaitingEdits && repair.model == failed_model
    }) {
        bail!("repair operation changed while its model failure was being recorded");
    }
    let repair = find_repair_mut(&mut state.persistent.repairs, operation_id)?;
    // Whatever comes next is a new instruction, published only after its
    // model has been checked.
    repair.instruction_id = None;
    repair.notice = None;
    record_failed_model(
        &capacity,
        failed_model,
        &mut repair.exhausted_terminal_models,
        &mut repair.unknown_usage_terminal_failures,
    );
    let exhausted = repair.exhausted_terminal_models.clone();
    let unknown_failures = repair.unknown_usage_terminal_failures.clone();
    let enabled = match enabled {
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
            return Ok(true);
        }
    };
    match choose_repair_model(
        shared.pick_repair_model,
        &capacity,
        &enabled,
        Some(failed_model),
        &exhausted,
        &unknown_failures,
    ) {
        RepairModelOutcome::Wait(wait) => {
            set_repair_capacity_wait_locked(shared, &mut state, operation_id, wait)?;
        }
        RepairModelOutcome::Model(next) => {
            move_repair_model_locked(shared, &mut state, operation_id, failed_model, next, reason)?;
        }
    }
    drop(state);
    shared.changed.notify_all();
    Ok(true)
}
