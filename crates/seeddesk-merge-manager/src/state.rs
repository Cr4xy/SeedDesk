use super::*;

pub(super) fn load_or_initialize_state(paths: &ManagerPaths) -> Result<PersistentState> {
    if paths.state_path.exists() {
        #[allow(clippy::disallowed_methods)]
        // host-open: the manager's own state folder, which every sandbox hides
        let bytes = fs::read(&paths.state_path)
            .with_context(|| format!("read manager state {}", paths.state_path.display()))?;
        let mut document: serde_json::Value =
            serde_json::from_slice(&bytes).context("decode persistent merge-manager state")?;
        retire_manager_run_repairs(&mut document);
        refuse_publication_debt(&document, &paths.state_path)?;
        let mut state: PersistentState =
            serde_json::from_value(document).context("decode persistent merge-manager state")?;
        if !(EARLIEST_READABLE_STATE_SCHEMA..=STATE_SCHEMA).contains(&state.schema) {
            bail!(
                "unsupported merge-manager state schema {} (readable {EARLIEST_READABLE_STATE_SCHEMA}..={STATE_SCHEMA})",
                state.schema,
            );
        }
        if state.repository_root != paths.repository_root {
            bail!(
                "manager state belongs to {}, not {}",
                state.repository_root.display(),
                paths.repository_root.display()
            );
        }
        normalize_loaded_repair_decision_state(&mut state);
        validate_loaded_repair_models(&state)?;
        state.schema = STATE_SCHEMA;
        return Ok(state);
    }

    Ok(PersistentState {
        schema: STATE_SCHEMA,
        repository_root: paths.repository_root.clone(),
        phase: ManagerPhase::Starting,
        pause_requested: None,
        canonical: CanonicalState::default(),
        integration: IntegrationState {
            repositories: Vec::new(),
            reference: INTEGRATION_REFERENCE.to_owned(),
            scratch_worktree: paths.scratch_worktree.clone(),
            oid: None,
            validated_oid: None,
            pending_publication_oid: None,
            prepared_candidate_id: None,
            expected_canonical_candidate_id: None,
            validation: None,
        },
        publication_debt: None,
        pending_landing: None,
        proposals: Vec::new(),
        repairs: Vec::new(),
        stable_repair_authorization: None,
        person_accepted_repairs: Vec::new(),
        open_dependency_decline: None,
        next_event_id: 1,
        validation_attempt: 0,
        validation_failures_since_merge: 0,
        validation_environment: new_validation_environment(),
        repository_pushes_follow: BTreeMap::new(),
        declined_remote_work: Vec::new(),
    })
}

/// Refuse a state that records a landing whose publication an older manager
/// still owed. Nothing settles such a record any more, so starting would drop
/// it unseen.
pub(super) fn refuse_publication_debt(document: &serde_json::Value, path: &Path) -> Result<()> {
    match document.get("publication_debt") {
        None | Some(serde_json::Value::Null) => Ok(()),
        Some(_) => bail!(
            "The merge manager does not start: its saved state {} records a landing whose publication an older merge manager still owed, and this one no longer publishes landings. Once that landing's commit is on the canonical branch, set \"publication_debt\" to null in that file.",
            path.display()
        ),
    }
}

/// The phases of a repair the manager ran itself, before every repair became
/// the work of a Mutator chat.
pub(super) const RETIRED_REPAIR_PHASES: [&str; 3] = [
    "awaiting_conflict_repair",
    "repairing",
    "waiting_for_repair_backend",
];

/// Migrates legacy manager-run repair state to idle so recovery resets the scratch checkout to the
/// repair base and restarts it in a Mutator chat. Drops obsolete agent logs, provider sessions,
/// guidance, and per-manager usage limits (now in shared account state).
pub(super) fn retire_manager_run_repairs(document: &mut serde_json::Value) {
    let Some(object) = document.as_object_mut() else {
        return;
    };
    object.remove("usage_limits");
    let decision_operation = match object.get("phase") {
        Some(phase) => {
            let name = phase.get("phase").and_then(serde_json::Value::as_str);
            let retired_decision = matches!(
                name,
                Some("awaiting_unexpected_repair_decision" | "awaiting_unexpected_stable_repair")
            ) && phase.get("repaired_oid").is_none();
            if name.is_some_and(|name| RETIRED_REPAIR_PHASES.contains(&name)) || retired_decision {
                let operation = retired_decision
                    .then(|| phase.get("operation_id").cloned())
                    .flatten();
                object.insert("phase".to_owned(), serde_json::json!({"phase": "idle"}));
                operation
            } else {
                None
            }
        }
        None => None,
    };
    let Some(repairs) = object
        .get_mut("repairs")
        .and_then(serde_json::Value::as_array_mut)
    else {
        return;
    };
    for repair in repairs {
        retire_manager_run_repair_fields(repair);
        let Some(repair) = repair.as_object_mut() else {
            continue;
        };
        let reopened = matches!(
            repair.get("status").and_then(serde_json::Value::as_str),
            Some("awaiting_decision" | "awaiting_stable_decision")
        ) && decision_operation.is_some()
            && repair.get("operation_id") == decision_operation.as_ref();
        if reopened {
            repair.insert(
                "status".to_owned(),
                serde_json::Value::from("awaiting_edits"),
            );
        }
    }
}

/// Strips legacy manager-run repair fields from both live and archived repair records. Even an
/// accepted decision reverts to awaiting a chat result since the stopped scratch Git operation is
/// no longer resumed.
pub(super) fn retire_manager_run_repair_fields(repair: &mut serde_json::Value) {
    let Some(repair) = repair.as_object_mut() else {
        return;
    };
    for field in ["guidance", "provider_session", "output_path"] {
        repair.remove(field);
    }
    if matches!(
        repair.get("status").and_then(serde_json::Value::as_str),
        Some("accepted_decision_edits" | "accepted_stable_edits")
    ) {
        repair.insert(
            "status".to_owned(),
            serde_json::Value::from("awaiting_edits"),
        );
    }
}

pub(super) fn new_validation_environment() -> String {
    Uuid::new_v4().simple().to_string()
}

pub(super) fn validate_loaded_repair_models(state: &PersistentState) -> Result<()> {
    for proposal in &state.proposals {
        if proposal.model != RepairModel::LegacyUnspecified
            && proposal.model.recorded_backend() != Some(proposal.backend)
        {
            bail!(
                "proposal {} has inconsistent model and backend",
                proposal.proposal_id
            );
        }
        if let ProposalStatus::Conflict {
            operation_id,
            integration_oid,
            ..
        } = &proposal.status
        {
            Uuid::parse_str(operation_id).with_context(|| {
                format!(
                    "proposal {} has an invalid conflict operation identity",
                    proposal.proposal_id
                )
            })?;
            validate_commit_oid_syntax(integration_oid).with_context(|| {
                format!(
                    "proposal {} has an invalid delegated integration commit",
                    proposal.proposal_id
                )
            })?;
        }
    }
    for repair in &state.repairs {
        if repair.model != RepairModel::LegacyUnspecified
            && repair.model.recorded_backend() != Some(repair.backend)
        {
            bail!(
                "repair {} has inconsistent model and backend",
                repair.operation_id
            );
        }
        for (label, models) in [
            ("exhausted", repair.exhausted_terminal_models.as_slice()),
            (
                "unknown-usage failure",
                repair.unknown_usage_terminal_failures.as_slice(),
            ),
        ] {
            // Any catalogued model may be marked once; an older manager
            // accepted only its frontier pair, so such a state is one-way.
            if models.len() > RepairModel::CATALOGUED.len()
                || models.contains(&RepairModel::LegacyUnspecified)
                || models
                    .iter()
                    .enumerate()
                    .any(|(index, model)| models[..index].contains(model))
            {
                bail!(
                    "repair {} has invalid {label} model evidence",
                    repair.operation_id
                );
            }
        }
    }
    Ok(())
}

pub(super) fn recover_interrupted_phase(state: &mut PersistentState) {
    // Candidate fields survive only for upgrade compatibility; source landing recovers from
    // pending_landing's exact Git endpoints, which must survive every interrupted phase transition.
    state.integration.prepared_candidate_id = None;
    if state.integration.pending_publication_oid.is_none() && state.pending_landing.is_none() {
        state.integration.expected_canonical_candidate_id = None;
    }

    let active_proposal = match &state.phase {
        ManagerPhase::PreparingProposal { proposal_id }
        | ManagerPhase::RebasingProposal { proposal_id, .. }
        | ManagerPhase::MergingProposal { proposal_id, .. } => Some(proposal_id.clone()),
        _ => None,
    };
    for proposal in &mut state.proposals {
        if proposal.status == ProposalStatus::Integrating
            && active_proposal.as_deref() != Some(proposal.proposal_id.as_str())
        {
            proposal.status = ProposalStatus::Queued;
        }
    }

    if matches!(state.phase, ManagerPhase::Validating { .. }) {
        // bwrap --die-with-parent ensures no validation child survives a crash, so partial state is
        // safe to discard.
        state.integration.validated_oid = None;
        state.integration.validation = None;
        state.phase = ManagerPhase::Idle;
    } else if matches!(
        state.phase,
        ManagerPhase::Landing { .. } | ManagerPhase::PublishingCanonical { .. }
    ) {
        // pending_landing is the durable source of truth. PublishingCanonical
        // can appear only in state written before publication was retired.
        state.phase = ManagerPhase::Idle;
    } else if matches!(
        state.phase,
        ManagerPhase::AdoptingCanonical { .. }
            | ManagerPhase::SyncingCanonical { .. }
            | ManagerPhase::MergingCanonical { .. }
            | ManagerPhase::PreparingProposal { .. }
            | ManagerPhase::RebasingProposal { .. }
            | ManagerPhase::MergingProposal { .. }
    ) {
        // Reconcile these durable Git intents against the manager-owned
        // worktree once runtime locks and event persistence are available.
    } else if state.phase.is_transactional() {
        state.phase = ManagerPhase::Blocked {
            reason: "the manager stopped during a transactional operation".to_owned(),
            recovery: format!(
                "inspect the manager-owned worktree at {} and explicitly resume after it is safe",
                state.integration.scratch_worktree.display()
            ),
        };
    } else if matches!(
        state.phase,
        ManagerPhase::Starting | ManagerPhase::ShuttingDown
    ) {
        state.phase = ManagerPhase::Idle;
    }

    if let ManagerPhase::WaitingForRepairCapacity { operation_id, .. } = &state.phase {
        let matching = state
            .repairs
            .iter()
            .find(|repair| repair.operation_id == *operation_id);
        if !matching.is_some_and(|repair| repair.status == RepairStatus::AwaitingEdits) {
            state.phase = ManagerPhase::Blocked {
                reason: format!(
                    "repair capacity wait references inconsistent operation {operation_id}"
                ),
                recovery: "inspect the durable repair records before explicitly resuming"
                    .to_owned(),
            };
            return;
        }
    }

    if let ManagerPhase::AwaitingUnexpectedRepairDecision {
        operation_id,
        broker_paths,
        ..
    } = &state.phase
    {
        let broker_authorized = broker_paths.is_empty()
            || state.stable_repair_authorization.as_deref() == Some(operation_id.as_str());
        let matching = state
            .repairs
            .iter()
            .find(|repair| repair.operation_id == *operation_id);
        match matching.map(|repair| repair.status) {
            Some(RepairStatus::AwaitingDecision) => return,
            Some(RepairStatus::Approved) if broker_authorized => return,
            _ => {
                state.phase = ManagerPhase::Blocked {
                    reason: format!(
                        "unexpected repair-decision phase references inconsistent operation {operation_id}"
                    ),
                    recovery: "inspect the durable repair record and captured patch before resuming"
                        .to_owned(),
                };
                return;
            }
        }
    }

    let awaiting_operation_id = match &state.phase {
        ManagerPhase::RepairingInChat { operation_id, .. }
        | ManagerPhase::AwaitingRepairApproval { operation_id, .. }
        | ManagerPhase::AwaitingUnexpectedRepairDecision { operation_id, .. }
        | ManagerPhase::WaitingForRepairCapacity { operation_id, .. } => Some(operation_id.clone()),
        _ => None,
    };
    if awaiting_operation_id
        .as_deref()
        .is_some_and(|operation_id| {
            state.repairs.iter().any(|repair| {
                repair.operation_id == operation_id
                    && matches!(
                        repair.status,
                        RepairStatus::Approved | RepairStatus::Rejected | RepairStatus::Superseded
                    )
            })
        })
    {
        // A terminal status with a still-pending phase is the durable intent
        // marker. Runtime recovery finishes the exact Git/ref transaction.
        return;
    }

    let pending = state
        .repairs
        .iter()
        .filter(|repair| {
            matches!(
                repair.status,
                RepairStatus::AwaitingEdits
                    | RepairStatus::AwaitingApproval
                    | RepairStatus::AwaitingDecision
            )
        })
        .cloned()
        .collect::<Vec<_>>();
    if pending.len() > 1 {
        state.phase = ManagerPhase::Blocked {
            reason: "multiple durable repair operations are simultaneously pending".to_owned(),
            recovery:
                "inspect the repair records and resolve exactly one operation before resuming"
                    .to_owned(),
        };
        return;
    }
    let Some(repair) = pending.first() else {
        if matches!(
            state.phase,
            ManagerPhase::RepairingInChat { .. }
                | ManagerPhase::AwaitingRepairApproval { .. }
                | ManagerPhase::AwaitingUnexpectedRepairDecision { .. }
                | ManagerPhase::WaitingForRepairCapacity { .. }
        ) {
            state.phase = ManagerPhase::Blocked {
                reason: "the visible repair phase has no matching durable pending repair"
                    .to_owned(),
                recovery: "inspect the durable state before explicitly resuming".to_owned(),
            };
        }
        return;
    };

    if let ManagerPhase::WaitingForRepairCapacity { operation_id, .. } = &state.phase {
        if operation_id == &repair.operation_id {
            return;
        }
    }
    if let Some(proposal_id) = &repair.proposal_id {
        if let Some(proposal) = state
            .proposals
            .iter_mut()
            .find(|proposal| proposal.proposal_id == *proposal_id)
        {
            proposal.status = match repair.status {
                RepairStatus::AwaitingEdits => ProposalStatus::AwaitingConflictRepair {
                    operation_id: repair.operation_id.clone(),
                },
                RepairStatus::AwaitingApproval => ProposalStatus::AwaitingRepairApproval {
                    operation_id: repair.operation_id.clone(),
                    repaired_oid: repair.resulting_oid.clone().unwrap_or_default(),
                },
                RepairStatus::AwaitingDecision => ProposalStatus::AwaitingConflictRepair {
                    operation_id: repair.operation_id.clone(),
                },
                RepairStatus::Approved | RepairStatus::Rejected | RepairStatus::Superseded => {
                    unreachable!()
                }
            };
        }
    }

    if matches!(
        state.phase,
        ManagerPhase::Paused { .. } | ManagerPhase::Blocked { .. }
    ) {
        return;
    }
    state.phase = repair_phase(repair, state);
}

pub(super) fn repair_phase(repair: &RepairRecord, state: &PersistentState) -> ManagerPhase {
    match repair.status {
        RepairStatus::AwaitingEdits => repair_chat_phase(repair, state),
        RepairStatus::AwaitingApproval => {
            let repaired_oid = repair.resulting_oid.clone().unwrap_or_default();
            if repaired_oid.is_empty() {
                ManagerPhase::Blocked {
                    reason: format!(
                        "repair {} awaits approval without an exact resulting commit",
                        repair.operation_id
                    ),
                    recovery: "inspect or reject the corrupt repair record before resuming"
                        .to_owned(),
                }
            } else {
                ManagerPhase::AwaitingRepairApproval {
                    operation_id: repair.operation_id.clone(),
                    repaired_oid,
                }
            }
        }
        RepairStatus::AwaitingDecision => ManagerPhase::Blocked {
            reason: format!(
                "repair {} lost its captured unexpected-change decision phase",
                repair.operation_id
            ),
            recovery:
                "inspect the durable patch evidence before explicitly recovering the operation"
                    .to_owned(),
        },
        RepairStatus::Approved | RepairStatus::Rejected | RepairStatus::Superseded => {
            ManagerPhase::Idle
        }
    }
}

/// Deletes least-recently-written files only when total size exceeds budget (never by age alone).
/// Protected files count toward the budget but are never removed, so the directory can remain over
/// budget.
pub(super) fn prune_output_logs(
    directory: &Path,
    protected: &HashSet<PathBuf>,
    budget: u64,
) -> Result<()> {
    let mut held = 0_u64;
    let mut removable = Vec::new();
    for entry in fs::read_dir(directory)
        .with_context(|| format!("list manager output logs in {}", directory.display()))?
    {
        let entry = entry?;
        let metadata = entry.metadata()?;
        if !metadata.is_file() {
            continue;
        }
        held = held.saturating_add(metadata.len());
        let path = entry.path();
        if !protected.contains(&path) {
            let modified = metadata.modified().unwrap_or(UNIX_EPOCH);
            removable.push((modified, path, metadata.len()));
        }
    }
    removable.sort();
    for (_, path, bytes) in removable {
        if held <= budget {
            break;
        }
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("remove manager output log {}", path.display()))
            }
        }
        held = held.saturating_sub(bytes);
    }
    Ok(())
}

pub(super) fn prune_manager_output_logs(shared: &Shared) -> Result<()> {
    prune_output_logs(
        &shared.paths.validation_directory,
        &manager_output_logs_in_use(shared)?,
        MAX_RETAINED_OUTPUT_LOG_BYTES,
    )?;
    let retired = shared
        .paths
        .validation_directory
        .join(RETIRED_REPAIR_SESSION_DIRECTORY);
    match fs::remove_dir_all(&retired) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| {
            format!(
                "remove the retired repair conversations in {}",
                retired.display()
            )
        }),
    }
}

/// The output the running gate is writing, the output of the phase the
/// manager is in, and every output a repair still waiting on a chat or a
/// person names.
pub(super) fn manager_output_logs_in_use(shared: &Shared) -> Result<HashSet<PathBuf>> {
    let state = shared.lock_state()?;
    let mut protected = HashSet::new();
    if let Some(validation) = &state.persistent.integration.validation {
        protected.insert(validation.output_path.clone());
    }
    match &state.persistent.phase {
        ManagerPhase::Validating { output_path, .. }
        | ManagerPhase::WaitingForValidationPrerequisite { output_path, .. } => {
            protected.insert(output_path.clone());
        }
        ManagerPhase::RepairingInChat {
            validation_output_path: Some(validation_output_path),
            ..
        } => {
            protected.insert(validation_output_path.clone());
        }
        ManagerPhase::AwaitingUnexpectedRepairDecision {
            patch_path,
            validation_output_path,
            ..
        } => {
            protected.insert(patch_path.clone());
            if let Some(validation_output_path) = validation_output_path {
                protected.insert(validation_output_path.clone());
            }
        }
        _ => {}
    }
    Ok(protected)
}

impl Shared {
    pub(super) fn lock_state(&self) -> Result<MutexGuard<'_, RuntimeState>> {
        self.state
            .lock()
            .map_err(|_| anyhow!("merge-manager state lock was poisoned"))
    }

    pub(super) fn is_shutdown(&self) -> Result<bool> {
        Ok(self.lock_state()?.shutdown)
    }

    pub(super) fn validation_stop_requested(&self, run: &ValidationRun) -> Result<bool> {
        Ok(self.lock_state()?.cancel_validation.as_ref() == Some(run))
    }

    pub(super) fn request_shutdown(&self) -> Result<()> {
        let mut state = self.lock_state()?;
        state.shutdown = true;
        // `shutdown` is runtime-only. Never overwrite the durable phase here:
        // it may be the sole discriminator for a completed replay awaiting a
        // ref update, an Approved/Rejected repair adoption, a pending source
        // publication, or a deliberate safety Block. A clean stop must be as
        // recoverable as a crash at the same instruction boundary.
        self.persist_locked(&state)?;
        self.changed.notify_all();
        self.supervision.notify();
        Ok(())
    }

    fn flake_gate_progress(
        &self,
        state: &RuntimeState,
    ) -> Option<seeddesk_workflow::merge_manager_protocol::FlakeGateProgress> {
        let activity = state.activity.as_ref()?;
        let ActivitySource::Validation {
            oid,
            attempt,
            stage,
        } = &activity.source;
        if activity.finished || stage != "Flake Gate" {
            return None;
        }
        // Which check it repeats is the Flake Gate's own record; where its
        // runs stand is its attempt's record in SDScheduler, which every
        // window reads itself.
        let record = live_gate::flake_record(
            &self.paths.scratch_worktree,
            state.persistent.integration.oid.as_deref(),
        );
        Some(
            seeddesk_workflow::merge_manager_protocol::FlakeGateProgress {
                check: record.as_ref().and_then(|record| record.check.clone()),
                required_repetitions: record.map_or(5, |record| record.required_repetitions),
                attempt_id: live_gate::manager_stage_attempt(oid, *attempt, stage),
            },
        )
    }

    pub(super) fn snapshot_locked(&self, state: &RuntimeState) -> ManagerSnapshot {
        // How far a validation has got is no part of the snapshot: every
        // window reads it from the validation's own attempt in SDScheduler,
        // `live_gate::manager_attempt` of the phase's candidate and attempt.
        ManagerSnapshot {
            flake_gate: self.flake_gate_progress(state),
            protocol_version: MERGE_MANAGER_PROTOCOL_VERSION,
            manager_pid: self.manager_pid,
            boot_id: self.boot_id.clone(),
            repository_root: self.paths.repository_root.clone(),
            state_directory: self.paths.state_directory.clone(),
            socket_path: self.paths.socket_path.clone(),
            phase: state.persistent.phase.clone(),
            pause_requested: state.persistent.pause_requested.clone(),
            canonical: state.persistent.canonical.clone(),
            integration: state.persistent.integration.clone(),
            proposals: state.persistent.proposals.clone(),
            repairs: state.persistent.repairs.clone(),
            activity: state.activity.clone(),
            oldest_event_id: state.events.oldest_id(),
            newest_event_id: state.events.newest_id().unwrap_or(0),
            next_reconcile_unix_ms: state.next_reconcile_unix_ms,
            dependency_approval: state.dependency_approval.clone(),
        }
    }

    pub(super) fn snapshot(&self) -> Result<ManagerSnapshot> {
        let state = self.lock_state()?;
        Ok(self.snapshot_locked(&state))
    }

    pub(super) fn persist(&self) -> Result<()> {
        let state = self.lock_state()?;
        self.persist_locked(&state)
    }

    pub(super) fn persist_locked(&self, state: &RuntimeState) -> Result<()> {
        atomic_write_json(&self.paths.state_path, &state.persistent)
    }

    /// Opens activity streaming for an upcoming child, replacing the previous child's output only
    /// when the next one launches so a finished run stays readable until then.
    pub(super) fn begin_activity(
        &self,
        source: ActivitySource,
        output_path: &Path,
    ) -> Result<ActivityRun> {
        let stream_id = Uuid::new_v4().to_string();
        {
            let mut state = self.lock_state()?;
            state.activity = Some(ActivityStream {
                stream_id: stream_id.clone(),
                source,
                output_path: output_path.to_path_buf(),
                started_unix_ms: unix_millis(),
                finished: false,
                lines: Vec::new(),
            });
        }
        self.changed.notify_all();
        Ok(ActivityRun {
            publisher: ActivityPublisher {
                state: Arc::clone(&self.state),
                changed: Arc::clone(&self.changed),
                stream_id,
            },
        })
    }

    pub(super) fn record_event(&self, kind: ManagerEventKind) -> Result<ManagerEvent> {
        let event = {
            let mut state = self.lock_state()?;
            self.record_event_locked(&mut state, kind)?
        };
        self.changed.notify_all();
        Ok(event)
    }

    pub(super) fn record_event_locked(
        &self,
        state: &mut RuntimeState,
        kind: ManagerEventKind,
    ) -> Result<ManagerEvent> {
        let event = ManagerEvent {
            event_id: state.persistent.next_event_id,
            timestamp_unix_ms: unix_millis(),
            kind,
        };
        let record = RecordedEvent::encode(&event)?;
        state.persistent.next_event_id = state.persistent.next_event_id.saturating_add(1);
        state.events.push(record, &event.kind);
        // Persist state and next_event_id before the event log so crashes never publish non-durable
        // transitions.
        self.persist_locked(state)?;
        state.events.persist_newest(&self.paths.event_path)?;
        Ok(event)
    }

    pub(super) fn set_phase(&self, phase: ManagerPhase) -> Result<()> {
        let changed = {
            let mut state = self.lock_state()?;
            self.set_phase_locked(&mut state, phase)?
        };
        if changed {
            self.changed.notify_all();
        }
        Ok(())
    }

    pub(super) fn set_phase_with_events(
        &self,
        phase: ManagerPhase,
        events: impl IntoIterator<Item = ManagerEventKind>,
    ) -> Result<()> {
        {
            let mut state = self.lock_state()?;
            let _ = self.set_phase_locked(&mut state, phase)?;
            for event in events {
                self.record_event_locked(&mut state, event)?;
            }
        }
        self.changed.notify_all();
        Ok(())
    }

    /// Enter one retryable wait without restating an identical diagnosis on
    /// every timer tick.  A changed reason is still an event, and leaving this
    /// phase before returning to it makes the same reason new again.
    pub(super) fn wait_in_phase_once(
        &self,
        phase: ManagerPhase,
        reason: impl Into<String>,
    ) -> Result<()> {
        let reason = bounded(&reason.into());
        let (phase_changed, event_recorded) = {
            let mut state = self.lock_state()?;
            let repeated = state.persistent.phase == phase
                && state.events.waiting_reason() == Some(reason.as_str());
            let phase_changed = self.set_phase_locked(&mut state, phase)?;
            if !repeated {
                self.record_event_locked(
                    &mut state,
                    ManagerEventKind::Waiting {
                        reason: reason.clone(),
                    },
                )?;
            }
            (phase_changed, !repeated)
        };
        if phase_changed || event_recorded {
            self.changed.notify_all();
        }
        Ok(())
    }

    pub(super) fn set_phase_locked(
        &self,
        state: &mut RuntimeState,
        phase: ManagerPhase,
    ) -> Result<bool> {
        self.set_phase_locked_with_hook(state, phase, || Ok(()))
    }

    /// Already-durable transactions remain admitted under Pause so half-written state is not
    /// stranded.
    pub(super) fn admit_transaction_locked(&self, state: &mut RuntimeState) -> Result<bool> {
        let Some(reason) = state.persistent.pause_requested.clone() else {
            return Ok(true);
        };
        if state.persistent.phase.is_transactional() {
            return Ok(true);
        }
        let _ = self.set_phase_locked(state, ManagerPhase::Paused { reason })?;
        Ok(false)
    }

    pub(super) fn begin_transaction(&self, phase: ManagerPhase) -> Result<bool> {
        debug_assert!(phase.is_transactional());
        let admitted = {
            let mut state = self.lock_state()?;
            if !self.admit_transaction_locked(&mut state)? {
                false
            } else {
                let _ = self.set_phase_locked(&mut state, phase)?;
                true
            }
        };
        self.changed.notify_all();
        Ok(admitted)
    }

    pub(super) fn set_phase_locked_with_hook<F>(
        &self,
        state: &mut RuntimeState,
        phase: ManagerPhase,
        after_phase_persisted: F,
    ) -> Result<bool>
    where
        F: FnOnce() -> Result<()>,
    {
        // Coerce Idle to Pause under lock so a racing non-transactional task cannot hide
        // pause_requested.
        let phase = if matches!(phase, ManagerPhase::Idle) {
            state
                .persistent
                .pause_requested
                .clone()
                .map_or(ManagerPhase::Idle, |reason| ManagerPhase::Paused { reason })
        } else {
            phase
        };
        if state.persistent.phase == phase {
            // Persist even on same-phase transitions because callers may have mutated adjacent
            // state.
            self.persist_locked(state)?;
            after_phase_persisted()?;
            return Ok(false);
        }
        let previous = state.persistent.phase.clone();
        state.persistent.phase = phase.clone();
        // Hold state lock across event persistence so competing transitions cannot reorder
        // PhaseChanged records.
        self.persist_locked(state)?;
        after_phase_persisted()?;
        self.record_event_locked(
            state,
            ManagerEventKind::PhaseChanged {
                from: Box::new(previous),
                to: Box::new(phase),
            },
        )?;
        Ok(true)
    }

    pub(super) fn wake(&self, reason: &str) -> Result<()> {
        {
            let mut state = self.lock_state()?;
            state.reconcile_generation = state.reconcile_generation.saturating_add(1);
            state.next_reconcile_unix_ms = unix_millis();
        }
        self.record_event(ManagerEventKind::ReconcileRequested {
            reason: bounded(reason),
        })?;
        self.changed.notify_all();
        Ok(())
    }

    pub(super) fn block(
        &self,
        reason: impl Into<String>,
        recovery: impl Into<String>,
    ) -> Result<()> {
        let reason = bounded(&reason.into());
        let recovery = bounded(&recovery.into());
        {
            let mut state = self.lock_state()?;
            let _ = self.set_phase_locked(
                &mut state,
                ManagerPhase::Blocked {
                    reason: reason.clone(),
                    recovery: recovery.clone(),
                },
            )?;
            self.record_event_locked(&mut state, ManagerEventKind::Blocked { reason, recovery })?;
        }
        self.changed.notify_all();
        Ok(())
    }
}

pub(super) fn atomic_write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let temporary = path.with_extension("tmp");
    #[allow(clippy::disallowed_methods)]
    // host-open: the manager's own state folder, which every sandbox hides
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(&temporary)
        .with_context(|| format!("open temporary state file {}", temporary.display()))?;
    serde_json::to_writer_pretty(&mut file, value)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    fs::rename(&temporary, path)
        .with_context(|| format!("publish durable state {}", path.display()))?;
    sync_parent(path)
}

pub(super) fn sync_parent(path: &Path) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("{} has no parent", path.display()))?;
    #[allow(clippy::disallowed_methods)]
    // host-open: the folder of a file the manager just wrote, in its own state or the chat store, which no sandbox can write
    File::open(parent)?.sync_all()?;
    Ok(())
}

pub(super) fn archive_finished_proposals(
    path: &Path,
    proposals: &mut Vec<ProposalRecord>,
) -> Result<()> {
    while proposals.len() >= PROPOSAL_HISTORY_TARGET {
        let Some(index) = proposals.iter().position(|proposal| {
            matches!(
                proposal.status,
                ProposalStatus::Landed { .. }
                    | ProposalStatus::Withdrawn
                    | ProposalStatus::Blocked { .. }
            )
        }) else {
            break;
        };
        append_archive(
            path,
            &ArchiveRecord::Proposal {
                archived_unix_ms: unix_millis(),
                proposal: &proposals[index],
            },
        )?;
        proposals.remove(index);
    }
    Ok(())
}

pub(super) fn make_repair_room(
    path: &Path,
    repairs: &mut Vec<RepairRecord>,
    protected_operation_id: Option<&str>,
) -> Result<()> {
    while repairs.len() >= MAX_REPAIR_RECORDS {
        let Some(index) = repairs.iter().position(|repair| {
            protected_operation_id != Some(repair.operation_id.as_str())
                && matches!(
                    repair.status,
                    RepairStatus::Approved | RepairStatus::Rejected | RepairStatus::Superseded
                )
        }) else {
            bail!(
                "merge-manager repair queue has {MAX_REPAIR_RECORDS} active records; resolve one before creating another"
            );
        };
        append_archive(
            path,
            &ArchiveRecord::Repair {
                archived_unix_ms: unix_millis(),
                repair: &repairs[index],
            },
        )?;
        repairs.remove(index);
    }
    Ok(())
}

pub(super) fn append_archive(path: &Path, record: &ArchiveRecord<'_>) -> Result<()> {
    #[allow(clippy::disallowed_methods)]
    // host-open: the manager's own state folder, which every sandbox hides
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("open merge-manager record archive {}", path.display()))?;
    serde_json::to_writer(&mut file, record)?;
    file.write_all(b"\n")?;
    file.sync_data()?;
    Ok(())
}

pub(super) fn unix_millis() -> u64 {
    seeddesk_core::clock::wall_unix_millis()
}

pub(super) fn bounded(value: &str) -> String {
    let mut result = value
        .chars()
        .filter(|character| !character.is_control() || *character == '\n')
        .take(MAX_DIAGNOSTIC_BYTES)
        .collect::<String>();
    if result.len() == MAX_DIAGNOSTIC_BYTES {
        result.push('…');
    }
    result
}
