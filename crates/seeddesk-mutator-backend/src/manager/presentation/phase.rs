use super::{
    proposals::{count_remaining_merges, remaining_merges_label, repair_decision_path_count},
    time::{civil_clock_label, local_broken_down_time, manager_event_timestamp},
};
use crate::short_oid;
use seeddesk_mutator_locale::panels::{
    format as panel_format, plural as panel_plural, text as panel_text,
};
use seeddesk_workflow::{
    live_gate::GateJobCounts,
    merge_manager_protocol::{
        ActivitySource, ManagerEventKind, ManagerPhase, ManagerSnapshot, ProposalStatus,
        RetryableOperationKind,
    },
};

/// How many lines of text one record adds to what an entry holds. Blank lines
/// are padding rather than something said, so they are not counted.
pub fn manager_text_lines(text: &str) -> usize {
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .count()
        .max(1)
}

/// Whether an event is one thing that happened rather than part of a stretch
/// of work: what a person opens this log to find, and what therefore keeps a
/// row of its own instead of joining the entry it fell inside.
pub fn manager_event_is_milestone(kind: &ManagerEventKind) -> bool {
    matches!(
        kind,
        ManagerEventKind::Started
            | ManagerEventKind::Stopped
            | ManagerEventKind::ProposalSubmitted { .. }
            | ManagerEventKind::ProposalStatusChanged { .. }
            | ManagerEventKind::Landed { .. }
            | ManagerEventKind::PauseRequested { .. }
    )
}

/// Episode title for `phase`; collapses `Idle` and `InspectingCanonical` to one title because
/// frequent canonical checks would otherwise flood the log and bury real work.
pub fn manager_episode_title(phase: &ManagerPhase) -> String {
    match phase {
        ManagerPhase::Idle | ManagerPhase::InspectingCanonical => panel_text("p1396").to_owned(),
        phase => manager_phase_title(phase),
    }
}

/// Episode title for a manager child activity when a client connects mid-run before seeing the
/// phase event; must match `manager_episode_title` so rows coalesce.
pub fn manager_activity_episode_title(source: &ActivitySource) -> String {
    match source {
        // Must match manager_episode_title strings so mid-run activity joins the phase entry
        // instead of splitting.
        ActivitySource::Validation { stage, .. } if stage == "Flake Gate" => {
            "Flake Gate".to_owned()
        }
        ActivitySource::Validation { .. } => {
            manager_validation_title(None, None, None, None, false)
        }
    }
}

pub fn gate_phase_label(phase: &str) -> Option<String> {
    match phase {
        "assembling_runtime" => Some(panel_text("gate.phase.assembling_runtime").to_owned()),
        "assembling_apps" => Some(panel_text("gate.phase.assembling_apps").to_owned()),
        _ => None,
    }
}

pub fn manager_validation_title(
    jobs: Option<&GateJobCounts>,
    estimate: Option<GateEstimate>,
    failures: Option<u32>,
    check_failures: Option<u32>,
    queued: bool,
) -> String {
    manager_validation_title_with_phase(jobs, estimate, failures, check_failures, queued, None)
}

pub fn manager_validation_title_with_phase(
    jobs: Option<&GateJobCounts>,
    estimate: Option<GateEstimate>,
    failures: Option<u32>,
    check_failures: Option<u32>,
    queued: bool,
    stage_phase: Option<&str>,
) -> String {
    let stage_label = stage_phase.and_then(gate_phase_label);
    let estimate = match (stage_label.is_some(), estimate) {
        (true, Some(GateEstimate::Estimating(mut whereabouts))) => {
            if whereabouts
                .phase
                .as_deref()
                .and_then(gate_phase_label)
                .is_some()
            {
                whereabouts.phase = None;
            }
            Some(GateEstimate::Estimating(whereabouts))
        }
        (_, estimate) => estimate,
    };
    let mode = if queued {
        let parts = [
            stage_label,
            Some(panel_text("p1500").to_owned()),
            check_failures.map(gate_check_failure_label),
            failures.map(gate_failure_label),
        ];
        let joined = parts.into_iter().flatten().collect::<Vec<_>>().join(", ");
        (!joined.is_empty()).then_some(joined)
    } else {
        let rest = running_gate_label(jobs, estimate, failures, check_failures);
        match (stage_label, rest) {
            (Some(stage), Some(rest)) => Some(format!("{stage}, {rest}")),
            (Some(stage), None) => Some(stage),
            (None, rest) => rest,
        }
    };
    match mode {
        Some(mode) => panel_format("p1397", &[("mode", mode.as_str())]),
        None => panel_text("p1398").to_owned(),
    }
}

pub fn manager_phase_title(phase: &ManagerPhase) -> String {
    match phase {
        ManagerPhase::Validating { .. } => manager_validation_title(None, None, None, None, false),
        phase => manager_phase_name(phase).to_owned(),
    }
}

/// Running gate ETA paired with the render-time clock (`now_unix_ms`) so callers can tell whether
/// `finish_unix_ms` is still in the future.
#[derive(Clone, Copy, Debug)]
pub struct GateEta {
    pub finish_unix_ms: u64,
    pub now_unix_ms: u64,
}

impl GateEta {
    /// Formats the ETA; once `finish_unix_ms` is past, switches to an overrun message instead of
    /// displaying a stale past clock time that reads as stuck.
    pub fn label(self) -> Option<String> {
        let clock = local_broken_down_time(self.finish_unix_ms)
            .as_ref()
            .map(civil_clock_label)?;
        Some(if self.finish_unix_ms > self.now_unix_ms {
            panel_format("p1399", &[("clock", clock.as_str())])
        } else {
            panel_format("p1400", &[("clock", clock.as_str())])
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GateWhereabouts {
    /// The gate's own phase running now, by the fixed name the gate gives it.
    pub phase: Option<String>,
    /// The repetition of a check running now, and how many its plan holds.
    pub repetition: Option<(u32, Option<u32>)>,
}

impl GateWhereabouts {
    fn label(&self) -> Option<String> {
        let repetition = self.repetition.map(|(index, of)| match of {
            Some(of) => panel_format(
                "p1401",
                &[("index", &format!("{}", index)), ("of", &format!("{}", of))],
            ),
            None => panel_format("p1402", &[("index", &format!("{}", index))]),
        });
        let phase = self.phase.as_deref().map(|phase| {
            if let Some(known) = gate_phase_label(phase) {
                return known;
            }
            let mut characters = phase.chars();
            characters.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(characters).collect()
            })
        });
        match (phase, repetition) {
            (Some(phase), Some(repetition)) => Some(format!("{phase}: {repetition}")),
            (phase, repetition) => phase.or(repetition),
        }
    }
}

#[derive(Clone, Debug)]
pub enum GateEstimate {
    Finish(GateEta),
    /// Shown when some jobs lack usable timing history rather than synthesizing a misleading ETA
    /// from unrelated work; pairs with `GateWhereabouts` to show progress.
    Estimating(GateWhereabouts),
}

impl GateEstimate {
    fn labels(self) -> [Option<String>; 2] {
        match self {
            Self::Finish(eta) => [eta.label(), None],
            Self::Estimating(whereabouts) => {
                [Some(panel_text("p1404").to_owned()), whereabouts.label()]
            }
        }
    }
}

/// Formats the parenthesized running-gate status from optional `jobs`, `estimate`, and `failures`;
/// `failures` stays visible even when `jobs` is `None` (unpublished) so line-of-work health remains
/// clear.
pub fn running_gate_label(
    jobs: Option<&GateJobCounts>,
    estimate: Option<GateEstimate>,
    failures: Option<u32>,
    check_failures: Option<u32>,
) -> Option<String> {
    let [estimate, whereabouts] = estimate.map_or([None, None], GateEstimate::labels);
    let parts = [
        jobs.map(running_gate_jobs_label),
        estimate,
        whereabouts,
        check_failures.map(gate_check_failure_label),
        failures.map(gate_failure_label),
    ];
    let label = parts.into_iter().flatten().collect::<Vec<_>>().join(", ");
    (!label.is_empty()).then_some(label)
}

pub fn running_gate_jobs_label(jobs: &GateJobCounts) -> String {
    let mut parts = Vec::new();
    if jobs.to_run() == 0 {
        parts.push(panel_text("p1407").to_owned());
    } else {
        parts.push(panel_plural(
            "manager.jobs_passed",
            u64::from(jobs.to_run()),
            &[
                ("passed", &jobs.passed.to_string()),
                ("count", &jobs.to_run().to_string()),
            ],
        ));
        if jobs.running > 0 {
            parts.push(panel_format(
                "p0360",
                &[("value0", &format!("{}", jobs.running))],
            ));
        }
        if jobs.failed > 0 {
            parts.push(panel_format(
                "p1409",
                &[("value0", &format!("{}", jobs.failed))],
            ));
        }
    }
    if jobs.proven > 0 {
        parts.push(panel_format(
            "p1410",
            &[("value0", &format!("{}", jobs.proven))],
        ));
    }
    parts.join(", ")
}

pub fn finished_gate_jobs_label(jobs: &GateJobCounts) -> String {
    let mut parts = Vec::new();
    if jobs.to_run() == 0 {
        parts.push(panel_text("p1411").to_owned());
    } else {
        parts.push(panel_plural(
            "manager.jobs_passed",
            u64::from(jobs.to_run()),
            &[
                ("passed", &jobs.passed.to_string()),
                ("count", &jobs.to_run().to_string()),
            ],
        ));
        if jobs.failed > 0 {
            parts.push(panel_format(
                "p1409",
                &[("value0", &format!("{}", jobs.failed))],
            ));
        }
        let unfinished = jobs.pending.saturating_add(jobs.running);
        if unfinished > 0 {
            parts.push(panel_format(
                "p1412",
                &[("unfinished", &format!("{}", unfinished))],
            ));
        }
    }
    if jobs.proven > 0 {
        parts.push(panel_plural(
            "manager.jobs_proven",
            u64::from(jobs.proven),
            &[("count", &jobs.proven.to_string())],
        ));
    }
    parts.join(", ")
}

/// Indicates a still-running gate already has failing checks (in-flight jobs finish after a
/// failure, so timer/ETA alone would look healthy). Callers omit this clause when `check_failures
/// == 0`.
pub fn gate_check_failure_label(check_failures: u32) -> String {
    if check_failures == 1 {
        panel_text("p1414").to_owned()
    } else {
        panel_format(
            "p1415",
            &[("check_failures", &format!("{}", check_failures))],
        )
    }
}

/// Formats total gate failures for this line of work; intentionally renders 0 explicitly (unlike
/// absent data) so watchers know no gates have failed yet.
pub fn gate_failure_label(failures: u32) -> String {
    if failures == 1 {
        panel_text("p1416").to_owned()
    } else {
        panel_format("p1417", &[("failures", &format!("{}", failures))])
    }
}

pub fn manager_activity_source(source: &ActivitySource) -> String {
    match source {
        ActivitySource::Validation { stage, attempt, .. } => panel_format(
            "p1418",
            &[
                ("stage", stage.as_str()),
                ("attempt", &format!("{}", attempt)),
            ],
        ),
    }
}

pub fn manager_phase_name(phase: &ManagerPhase) -> &'static str {
    panel_text(manager_phase_key(phase))
}

pub fn manager_phase_key(phase: &ManagerPhase) -> &'static str {
    match phase {
        ManagerPhase::Starting => "p1419",
        ManagerPhase::Idle => "p1420",
        ManagerPhase::InspectingCanonical => "p1421",
        ManagerPhase::AdoptingCanonical { .. } => "p1422",
        ManagerPhase::SyncingCanonical { .. } => "p1423",
        ManagerPhase::MergingCanonical { .. } => "p1424",
        ManagerPhase::PreparingProposal { .. } => "p1425",
        ManagerPhase::RebasingProposal { .. } => "p1426",
        ManagerPhase::MergingProposal { .. } => "p1427",
        ManagerPhase::RepairingInChat {
            operation:
                seeddesk_workflow::merge_manager_protocol::GitOperationKind::ValidationFailure,
            ..
        } => "p1428",
        ManagerPhase::RepairingInChat {
            operation:
                seeddesk_workflow::merge_manager_protocol::GitOperationKind::DeclinedDependencyLanding,
            ..
        } => "manager.phase.declined_dependency_landing",
        ManagerPhase::RepairingInChat { .. } => "p1429",
        ManagerPhase::AwaitingRepairApproval { .. } => "p1430",
        ManagerPhase::AwaitingUnexpectedRepairDecision {
            broker_paths,
            acceptance_paths,
            ..
        } if broker_paths.is_empty()
            && !acceptance_paths.is_empty()
            && acceptance_paths.iter().all(|path| {
                seeddesk_workflow::merge_manager_protocol::is_dependency_audit_path(path)
            }) =>
        {
            "p1431"
        }
        ManagerPhase::AwaitingUnexpectedRepairDecision {
            broker_paths,
            acceptance_paths,
            ..
        } => match (broker_paths.is_empty(), acceptance_paths.is_empty()) {
            (false, false) => "p1432",
            (false, true) => "p1433",
            (true, false) => "p1434",
            (true, true) => "p1435",
        },
        ManagerPhase::Validating { .. } => "p1398",
        ManagerPhase::WaitingForValidationPrerequisite { .. } => "p1436",
        ManagerPhase::WaitingForRepairCapacity { .. } => "p1437",
        ManagerPhase::WaitingForRetryableOperation { .. } => "p1438",
        ManagerPhase::WaitingForCleanCheckout { .. } => "p1439",
        ManagerPhase::ReadyToLand { .. } => "p1440",
        ManagerPhase::Landing { .. } => "p1441",
        ManagerPhase::PublishingCanonical { .. } => "p1442",
        ManagerPhase::Paused { .. } => "p0100",
        ManagerPhase::Blocked { .. } => "p0934",
        ManagerPhase::ShuttingDown => "p1443",
    }
}

pub fn manager_flake_detail(
    flake: &seeddesk_workflow::merge_manager_protocol::FlakeGateProgress,
    repetition: Option<u32>,
) -> String {
    panel_format(
        "p1444",
        &[
            (
                "value0",
                flake.check.as_deref().unwrap_or(panel_text("p1445")),
            ),
            ("value1", &format!("{}", repetition.unwrap_or(1))),
            ("value2", &format!("{}", flake.required_repetitions)),
        ],
    )
}

pub fn manager_phase_detail(snapshot: &ManagerSnapshot) -> String {
    if let Some(flake) = &snapshot.flake_gate {
        return manager_flake_detail(flake, None);
    }
    let remaining = remaining_merges_label(count_remaining_merges(&snapshot.proposals));
    match &snapshot.phase {
        ManagerPhase::Idle => panel_format(
            "p1446",
            &[
                ("remaining", remaining.as_str()),
                (
                    "value0",
                    if snapshot.canonical.clean {
                        panel_text("p1447")
                    } else {
                        panel_text("p1448")
                    },
                ),
            ],
        ),
        ManagerPhase::AdoptingCanonical { branch, oid } => panel_format(
            "p1449",
            &[
                ("branch", branch.as_str()),
                ("value0", short_oid(oid)),
                ("remaining", remaining.as_str()),
            ],
        ),
        ManagerPhase::SyncingCanonical { from_oid, onto_oid } => panel_format(
            "p1450",
            &[
                ("value0", short_oid(onto_oid)),
                ("value1", short_oid(from_oid)),
                ("remaining", remaining.as_str()),
            ],
        ),
        ManagerPhase::MergingCanonical {
            integration_oid,
            canonical_oid,
        } => panel_format(
            "p1451",
            &[
                ("value0", short_oid(canonical_oid)),
                ("value1", short_oid(integration_oid)),
                ("remaining", remaining.as_str()),
            ],
        ),
        ManagerPhase::PreparingProposal { proposal_id }
        | ManagerPhase::RebasingProposal { proposal_id, .. }
        | ManagerPhase::MergingProposal { proposal_id, .. } => panel_format(
            "p1452",
            &[
                ("proposal_id", proposal_id.as_str()),
                ("remaining", remaining.as_str()),
            ],
        ),
        ManagerPhase::RepairingInChat {
            operation:
                seeddesk_workflow::merge_manager_protocol::GitOperationKind::DeclinedDependencyLanding,
            base_oid,
            ..
        } => panel_format(
            "manager.phase.declined_dependency_detail",
            &[
                ("oid", short_oid(base_oid)),
                ("remaining", remaining.as_str()),
            ],
        ),
        ManagerPhase::RepairingInChat { .. } => {
            format!("{}; {remaining}", repair_chat_progress(&snapshot.phase))
        }
        ManagerPhase::AwaitingRepairApproval {
            operation_id,
            repaired_oid,
        } => panel_format(
            "p1454",
            &[
                ("operation_id", operation_id.as_str()),
                ("value0", short_oid(repaired_oid)),
                ("remaining", remaining.as_str()),
            ],
        ),
        ManagerPhase::AwaitingUnexpectedRepairDecision {
            operation_id,
            broker_paths,
            acceptance_paths,
            ..
        } if broker_paths.is_empty()
            && !acceptance_paths.is_empty()
            && acceptance_paths.iter().all(|path| {
                seeddesk_workflow::merge_manager_protocol::is_dependency_audit_path(path)
            }) =>
        {
            panel_format(
                "p1455",
                &[
                    ("operation_id", operation_id.as_str()),
                    ("remaining", remaining.as_str()),
                ],
            )
        }
        ManagerPhase::AwaitingUnexpectedRepairDecision {
            operation_id,
            broker_paths,
            acceptance_paths,
            ..
        } => {
            let key = if acceptance_paths.iter().any(|path| {
                seeddesk_workflow::merge_manager_protocol::is_dependency_audit_path(path)
            }) {
                "manager.repair_changes_audits"
            } else {
                "manager.repair_changes"
            };
            panel_format(
                key,
                &[
                    ("operation_id", operation_id.as_str()),
                    (
                        "value0",
                        &repair_decision_path_count(broker_paths, acceptance_paths).to_string(),
                    ),
                    ("remaining", remaining.as_str()),
                ],
            )
        }
        // An ordinary run's log is behind its own row on the page; its path
        // is not something to read in the status line.
        ManagerPhase::Validating { oid, attempt, .. } => panel_format(
            "p1458",
            &[
                ("value0", short_oid(oid)),
                ("attempt", &format!("{}", attempt)),
                ("remaining", remaining.as_str()),
            ],
        ),
        ManagerPhase::WaitingForValidationPrerequisite {
            oid,
            reason,
            output_path,
        } => panel_format(
            "p1459",
            &[
                ("value0", short_oid(oid)),
                ("reason", reason.as_str()),
                ("value1", &format!("{}", output_path.display())),
                ("remaining", remaining.as_str()),
            ],
        ),
        ManagerPhase::WaitingForRepairCapacity {
            operation_id,
            retry_not_before_unix_ms,
            reason,
        } => panel_format(
            "p1460",
            &[
                ("operation_id", operation_id.as_str()),
                ("reason", reason.as_str()),
                (
                    "value0",
                    &manager_event_timestamp(*retry_not_before_unix_ms),
                ),
                ("remaining", remaining.as_str()),
            ],
        ),
        ManagerPhase::WaitingForRetryableOperation {
            operation,
            proposal_id,
            oid,
            reason,
        } => panel_format(
            "p1461",
            &[
                ("value0", retryable_operation_name(*operation)),
                ("value1", short_oid(oid)),
                (
                    "value2",
                    &proposal_id
                        .as_ref()
                        .map(|proposal_id| {
                            panel_format("p1462", &[("proposal_id", proposal_id.as_str())])
                        })
                        .unwrap_or_default(),
                ),
                ("reason", reason.as_str()),
                ("remaining", remaining.as_str()),
            ],
        ),
        ManagerPhase::WaitingForCleanCheckout { integration_oid } => panel_format(
            "p1463",
            &[
                ("value0", short_oid(integration_oid)),
                ("remaining", remaining.as_str()),
            ],
        ),
        ManagerPhase::ReadyToLand { integration_oid }
            if snapshot
                .dependency_approval
                .as_ref()
                .is_some_and(|question| question.holding) =>
        {
            panel_format(
                "manager.phase.waiting_dependency_approval",
                &[
                    ("oid", short_oid(integration_oid)),
                    ("remaining", remaining.as_str()),
                ],
            )
        }
        ManagerPhase::ReadyToLand { integration_oid } => panel_format(
            "p1464",
            &[
                ("value0", short_oid(integration_oid)),
                ("remaining", remaining.as_str()),
            ],
        ),
        ManagerPhase::Landing {
            integration_oid, ..
        } => panel_format(
            "p1465",
            &[
                ("value0", short_oid(integration_oid)),
                ("remaining", remaining.as_str()),
            ],
        ),
        ManagerPhase::PublishingCanonical { oid } => panel_format(
            "p1466",
            &[
                ("value0", short_oid(oid)),
                ("remaining", remaining.as_str()),
            ],
        ),
        ManagerPhase::Paused { reason } => format!("{reason}; {remaining}"),
        ManagerPhase::Blocked { reason, recovery } => {
            format!("{reason}; {recovery}; {remaining}")
        }
        ManagerPhase::Starting | ManagerPhase::InspectingCanonical | ManagerPhase::ShuttingDown => {
            panel_format("p1469", &[("remaining", remaining.as_str())])
        }
    }
}

pub fn manager_phase_event_detail(phase: &ManagerPhase) -> String {
    match phase {
        ManagerPhase::RepairingInChat {
            operation:
                seeddesk_workflow::merge_manager_protocol::GitOperationKind::DeclinedDependencyLanding,
            base_oid,
            ..
        } => panel_format(
            "manager.phase.declined_dependency_event",
            &[("oid", short_oid(base_oid))],
        ),
        ManagerPhase::RepairingInChat { .. } => repair_chat_progress(phase),
        ManagerPhase::WaitingForValidationPrerequisite {
            oid,
            reason,
            output_path,
        } => panel_format(
            "p1470",
            &[
                ("value0", short_oid(oid)),
                ("reason", reason.as_str()),
                ("value1", &format!("{}", output_path.display())),
            ],
        ),
        ManagerPhase::WaitingForRepairCapacity {
            operation_id,
            retry_not_before_unix_ms,
            reason,
        } => panel_format(
            "p1471",
            &[
                ("operation_id", operation_id.as_str()),
                ("reason", reason.as_str()),
                (
                    "value0",
                    &manager_event_timestamp(*retry_not_before_unix_ms),
                ),
            ],
        ),
        ManagerPhase::WaitingForRetryableOperation {
            operation,
            proposal_id,
            oid,
            reason,
        } => panel_format(
            "p1472",
            &[
                ("value0", retryable_operation_name(*operation)),
                ("value1", short_oid(oid)),
                (
                    "value2",
                    &proposal_id
                        .as_ref()
                        .map(|proposal_id| {
                            panel_format("p1462", &[("proposal_id", proposal_id.as_str())])
                        })
                        .unwrap_or_default(),
                ),
                ("reason", reason.as_str()),
            ],
        ),
        ManagerPhase::Blocked { reason, recovery } => format!("{reason}; {recovery}"),
        ManagerPhase::Paused { reason } => reason.clone(),
        _ => panel_format("p1474", &[("value0", manager_phase_name(phase))]),
    }
}

pub fn manager_event_summary(kind: &ManagerEventKind) -> String {
    match kind {
        ManagerEventKind::Started => panel_text("p1475").to_owned(),
        ManagerEventKind::Stopped => panel_text("p1476").to_owned(),
        ManagerEventKind::ReconcileRequested { reason } => {
            panel_format("p1477", &[("reason", reason.as_str())])
        }
        ManagerEventKind::PauseRequested { reason } => {
            panel_format("p1478", &[("reason", reason.as_str())])
        }
        ManagerEventKind::PhaseChanged { to, .. } => {
            panel_format("p1474", &[("value0", manager_phase_name(to))])
        }
        ManagerEventKind::CanonicalObserved { branch, oid, clean } => panel_format(
            "p1479",
            &[
                ("branch", branch.as_str()),
                ("value0", short_oid(oid)),
                (
                    "value1",
                    if *clean {
                        panel_text("p1447")
                    } else {
                        panel_text("p1448")
                    },
                ),
            ],
        ),
        ManagerEventKind::ProposalSubmitted {
            proposal_id,
            commit_oid,
        } => panel_format(
            "p1480",
            &[
                ("proposal_id", proposal_id.as_str()),
                ("value0", short_oid(commit_oid)),
            ],
        ),
        ManagerEventKind::ProposalStatusChanged {
            proposal_id,
            status,
        } => panel_format(
            "p1481",
            &[
                ("proposal_id", proposal_id.as_str()),
                ("value0", proposal_status_name(status)),
            ],
        ),
        ManagerEventKind::GitOperationStarted { operation_id, .. } => {
            panel_format("p1482", &[("operation_id", operation_id.as_str())])
        }
        ManagerEventKind::GitOperationFinished {
            operation_id,
            resulting_oid,
        } => panel_format(
            "p1483",
            &[
                ("operation_id", operation_id.as_str()),
                ("value0", short_oid(resulting_oid)),
            ],
        ),
        ManagerEventKind::UnexpectedRepairDecision {
            operation_id,
            broker_paths,
            acceptance_paths,
            ..
        } => panel_format(
            "p1484",
            &[
                ("operation_id", operation_id.as_str()),
                (
                    "value0",
                    &repair_decision_path_count(broker_paths, acceptance_paths).to_string(),
                ),
            ],
        ),
        ManagerEventKind::RepairDelegated {
            operation_id,
            model,
            attempt,
            notice,
            ..
        } => match notice {
            Some(notice) => panel_format(
                "p1485",
                &[
                    ("operation_id", operation_id.as_str()),
                    ("value0", model.label()),
                    ("notice", notice.as_str()),
                ],
            ),
            None => panel_format(
                "p1486",
                &[
                    ("operation_id", operation_id.as_str()),
                    ("value0", model.label()),
                    ("attempt", &format!("{}", attempt)),
                ],
            ),
        },
        ManagerEventKind::RepairChatBound { operation_id, .. } => {
            panel_format("p1487", &[("operation_id", operation_id.as_str())])
        }
        ManagerEventKind::RepairChatAttemptEnded {
            operation_id,
            model,
            ..
        } => panel_format(
            "p1488",
            &[
                ("value0", model.label()),
                ("operation_id", operation_id.as_str()),
            ],
        ),
        ManagerEventKind::RepairModelEscalated {
            operation_id,
            from,
            to,
            reason,
        } => panel_format(
            "p1489",
            &[
                ("operation_id", operation_id.as_str()),
                ("value0", from.label()),
                ("value1", to.label()),
                ("reason", reason.as_str()),
            ],
        ),
        ManagerEventKind::RepairCapacityUnavailable {
            operation_id,
            retry_not_before_unix_ms,
            reason,
        } => panel_format(
            "p1471",
            &[
                ("operation_id", operation_id.as_str()),
                ("reason", reason.as_str()),
                (
                    "value0",
                    &manager_event_timestamp(*retry_not_before_unix_ms),
                ),
            ],
        ),
        ManagerEventKind::ValidationStarted { oid, attempt, .. } => panel_format(
            "p1490",
            &[
                ("value0", short_oid(oid)),
                ("attempt", &format!("{}", attempt)),
            ],
        ),
        ManagerEventKind::ValidationFinished { oid, success, .. } => panel_format(
            "p1491",
            &[
                ("value0", short_oid(oid)),
                (
                    "value1",
                    if *success {
                        "passed"
                    } else {
                        panel_text("p0604")
                    },
                ),
            ],
        ),
        ManagerEventKind::ValidationCancelled { oid, attempt, .. } => panel_format(
            "p1492",
            &[
                ("value0", short_oid(oid)),
                ("attempt", &format!("{}", attempt)),
            ],
        ),
        ManagerEventKind::ValidationPrerequisiteUnavailable { oid, reason, .. } => panel_format(
            "p1493",
            &[("value0", short_oid(oid)), ("reason", reason.as_str())],
        ),
        ManagerEventKind::Waiting { reason } => {
            panel_format("p1494", &[("reason", reason.as_str())])
        }
        ManagerEventKind::Landed { oid } => panel_format("p1495", &[("value0", short_oid(oid))]),
        ManagerEventKind::PublicationStarted { oid } => {
            panel_format("p1496", &[("value0", short_oid(oid))])
        }
        ManagerEventKind::PublicationFinished { oid } => {
            panel_format("p1497", &[("value0", short_oid(oid))])
        }
        ManagerEventKind::Blocked { reason, recovery } => panel_format(
            "p1498",
            &[("reason", reason.as_str()), ("recovery", recovery.as_str())],
        ),
        ManagerEventKind::DependencyApprovalChanged { question } => match question {
            Some(question) => panel_format(
                "manager.event.dependency_approval_needed",
                &[("oid", short_oid(&question.commit_oid))],
            ),
            None => panel_text("manager.event.dependency_approval_cleared").to_owned(),
        },
        ManagerEventKind::Diagnostic { message } => message.clone(),
    }
}

pub fn proposal_status_name(status: &ProposalStatus) -> &'static str {
    panel_text(proposal_status_key(status))
}

pub fn proposal_status_key(status: &ProposalStatus) -> &'static str {
    match status {
        ProposalStatus::AwaitingApproval => "p1499",
        ProposalStatus::Queued => "p1500",
        ProposalStatus::Integrating => "p1501",
        ProposalStatus::Conflict { .. } => "p1502",
        ProposalStatus::AwaitingConflictRepair { .. } => "p1503",
        ProposalStatus::AwaitingRepairApproval { .. } => "p1504",
        ProposalStatus::Integrated { .. } => "p1505",
        ProposalStatus::Landed { .. } => "p1506",
        ProposalStatus::Withdrawn => "p1507",
        ProposalStatus::Blocked { .. } => "manager.status.blocked",
    }
}

pub fn retryable_operation_name(operation: RetryableOperationKind) -> &'static str {
    match operation {
        RetryableOperationKind::InspectCanonical => panel_text("p1508"),
        RetryableOperationKind::SynchronizeCanonical => panel_text("p1509"),
        RetryableOperationKind::IntegrateProposal => panel_text("p1510"),
        RetryableOperationKind::ValidateCandidate => panel_text("p1511"),
        RetryableOperationKind::PrepareCandidate => panel_text("p1512"),
        RetryableOperationKind::PublishCanonical => panel_text("p1513"),
        RetryableOperationKind::JudgeDependencies => panel_text("manager.retry.judge_dependencies"),
    }
}

fn repair_chat_progress(phase: &ManagerPhase) -> String {
    let ManagerPhase::RepairingInChat {
        operation_id,
        model,
        instruction_id,
        notice,
        repair_chat,
        ..
    } = phase
    else {
        return String::new();
    };
    let carrier = if repair_chat.is_some() {
        panel_text("p1514")
    } else {
        panel_text("p1515")
    };
    let progress = if instruction_id.is_none() {
        panel_format("p1516", &[("value0", model.label()), ("carrier", carrier)])
    } else {
        panel_format("p1517", &[("value0", model.label()), ("carrier", carrier)])
    };
    match notice {
        Some(notice) => panel_format(
            "p1518",
            &[
                ("operation_id", operation_id.as_str()),
                ("progress", progress.as_str()),
                ("notice", notice.as_str()),
            ],
        ),
        None => panel_format(
            "p1519",
            &[
                ("operation_id", operation_id.as_str()),
                ("progress", progress.as_str()),
            ],
        ),
    }
}
