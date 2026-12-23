use seeddesk_workflow::merge_manager_protocol::{
    ActivityLine, ActivitySource, ActivityStream, CanonicalState, DependencyApprovalQuestion,
    IntegrationState, ManagerPhase, ManagerSnapshot, ProposalRecord, ProposalStatus,
    RepairChatBinding, RepairRecord, ValidationFailureContext, ValidationRecord,
};
use sha2::{Digest, Sha256};
use std::{
    mem,
    path::{Path, PathBuf},
};

/// Retains a UTF-8 prefix within `limit` with an omission marker; manager text is diagnostic only,
/// so bounding prevents peer-chosen allocation sizes.
pub fn bounded_manager_text(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    const MARKER: &str = "\u{2026} [truncated]";
    if limit <= MARKER.len() {
        let mut end = limit;
        while !MARKER.is_char_boundary(end) {
            end -= 1;
        }
        return MARKER[..end].to_owned();
    }
    let mut end = limit - MARKER.len();
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut retained = String::with_capacity(limit);
    retained.push_str(&text[..end]);
    retained.push_str(MARKER);
    retained
}

/// Bounds opaque identities with a SHA-256 digest of the omitted suffix so distinct IDs sharing a
/// long prefix do not collide in boot-reset or stream-deduplication checks.
pub fn bounded_manager_identity(identity: &str, limit: usize) -> String {
    if identity.len() <= limit {
        return identity.to_owned();
    }
    let digest = seeddesk_core::digest::hex(Sha256::digest(identity.as_bytes()));
    let suffix = format!("\u{2026} [sha256:{digest}]");
    if limit <= suffix.len() {
        return digest[..limit.min(digest.len())].to_owned();
    }
    let mut end = limit - suffix.len();
    while !identity.is_char_boundary(end) {
        end -= 1;
    }
    let mut retained = String::with_capacity(limit);
    retained.push_str(&identity[..end]);
    retained.push_str(&suffix);
    retained
}

pub fn bounded_manager_path(path: &Path, limit: usize) -> PathBuf {
    if path.as_os_str().len() <= limit {
        path.to_owned()
    } else {
        PathBuf::from("<manager output path omitted: too long>")
    }
}

/// Counts heap bytes retained after moving the decoded `Box` into an `Arc`: fixed fields once per
/// container plus nested heap allocations using `Vec` capacity (not length) so spare capacity is
/// charged.
pub fn manager_snapshot_allocation_bytes(snapshot: &ManagerSnapshot) -> usize {
    mem::size_of::<ManagerSnapshot>()
        .saturating_add(mem::size_of::<usize>() * 2) // Arc strong/weak counters.
        .saturating_add(manager_string_allocation(&snapshot.boot_id))
        .saturating_add(manager_path_allocation(&snapshot.repository_root))
        .saturating_add(manager_path_allocation(&snapshot.state_directory))
        .saturating_add(manager_path_allocation(&snapshot.socket_path))
        .saturating_add(manager_phase_allocation(&snapshot.phase))
        .saturating_add(manager_optional_string_allocation(
            snapshot
                .flake_gate
                .as_ref()
                .and_then(|flake| flake.check.as_ref()),
        ))
        .saturating_add(manager_optional_string_allocation(
            snapshot.pause_requested.as_ref(),
        ))
        .saturating_add(manager_canonical_allocation(&snapshot.canonical))
        .saturating_add(manager_integration_allocation(&snapshot.integration))
        .saturating_add(manager_vec_allocation(&snapshot.proposals))
        .saturating_add(
            snapshot
                .proposals
                .iter()
                .map(manager_proposal_allocation)
                .sum::<usize>(),
        )
        .saturating_add(manager_vec_allocation(&snapshot.repairs))
        .saturating_add(
            snapshot
                .repairs
                .iter()
                .map(manager_repair_allocation)
                .sum::<usize>(),
        )
        .saturating_add(
            snapshot
                .activity
                .as_ref()
                .map_or(0, manager_activity_allocation),
        )
        .saturating_add(
            snapshot
                .dependency_approval
                .as_ref()
                .map_or(0, manager_dependency_approval_allocation),
        )
}

fn manager_dependency_approval_allocation(question: &DependencyApprovalQuestion) -> usize {
    let mut bytes = manager_string_allocation(&question.commit_oid)
        .saturating_add(manager_vec_allocation(&question.repositories))
        .saturating_add(manager_vec_allocation(&question.releases))
        .saturating_add(manager_vec_allocation(&question.refusals))
        .saturating_add(manager_optional_string_allocation(
            question.decline_operation_id.as_ref(),
        ));
    for repo in &question.repositories {
        bytes = bytes
            .saturating_add(manager_string_allocation(&repo.name))
            .saturating_add(manager_string_allocation(&repo.oid));
    }
    for release in &question.releases {
        bytes = bytes
            .saturating_add(manager_string_allocation(&release.ecosystem))
            .saturating_add(manager_string_allocation(&release.name))
            .saturating_add(manager_string_allocation(&release.version))
            .saturating_add(manager_string_allocation(&release.sha256))
            .saturating_add(manager_string_allocation(&release.reason))
            .saturating_add(manager_optional_string_allocation(
                release.eligible_date.as_ref(),
            ))
            .saturating_add(manager_vec_allocation(&release.criteria));
        for criterion in &release.criteria {
            bytes = bytes.saturating_add(manager_string_allocation(criterion));
        }
    }
    for refusal in &question.refusals {
        bytes = bytes.saturating_add(manager_string_allocation(refusal));
    }
    bytes
}

pub fn manager_string_allocation(value: &String) -> usize {
    value.capacity()
}

pub fn manager_optional_string_allocation(value: Option<&String>) -> usize {
    value.map_or(0, manager_string_allocation)
}

pub fn manager_path_allocation(value: &PathBuf) -> usize {
    value.capacity()
}

pub fn manager_optional_path_allocation(value: Option<&PathBuf>) -> usize {
    value.map_or(0, manager_path_allocation)
}

pub fn manager_vec_allocation<T>(value: &Vec<T>) -> usize {
    value.capacity().saturating_mul(mem::size_of::<T>())
}

pub fn manager_string_vec_allocation(value: &Vec<String>) -> usize {
    manager_vec_allocation(value)
        .saturating_add(value.iter().map(manager_string_allocation).sum::<usize>())
}

pub fn manager_canonical_allocation(canonical: &CanonicalState) -> usize {
    manager_optional_string_allocation(canonical.branch.as_ref())
        .saturating_add(manager_optional_string_allocation(
            canonical.observed_oid.as_ref(),
        ))
        .saturating_add(manager_optional_string_allocation(
            canonical.integration_base_oid.as_ref(),
        ))
}

pub fn manager_integration_allocation(integration: &IntegrationState) -> usize {
    manager_string_allocation(&integration.reference)
        .saturating_add(manager_path_allocation(&integration.scratch_worktree))
        .saturating_add(manager_optional_string_allocation(integration.oid.as_ref()))
        .saturating_add(manager_optional_string_allocation(
            integration.validated_oid.as_ref(),
        ))
        .saturating_add(manager_optional_string_allocation(
            integration.pending_publication_oid.as_ref(),
        ))
        .saturating_add(manager_optional_string_allocation(
            integration.prepared_candidate_id.as_ref(),
        ))
        .saturating_add(manager_optional_string_allocation(
            integration.expected_canonical_candidate_id.as_ref(),
        ))
        .saturating_add(
            integration
                .validation
                .as_ref()
                .map_or(0, manager_validation_allocation),
        )
}

pub fn manager_validation_allocation(validation: &ValidationRecord) -> usize {
    manager_string_allocation(&validation.oid)
        .saturating_add(manager_path_allocation(&validation.output_path))
}

pub fn manager_phase_allocation(phase: &ManagerPhase) -> usize {
    match phase {
        ManagerPhase::Starting
        | ManagerPhase::Idle
        | ManagerPhase::InspectingCanonical
        | ManagerPhase::ShuttingDown => 0,
        ManagerPhase::AdoptingCanonical { branch, oid } => {
            manager_string_allocation(branch).saturating_add(manager_string_allocation(oid))
        }
        ManagerPhase::SyncingCanonical { from_oid, onto_oid } => {
            manager_string_allocation(from_oid).saturating_add(manager_string_allocation(onto_oid))
        }
        ManagerPhase::MergingCanonical {
            integration_oid,
            canonical_oid,
        } => manager_string_allocation(integration_oid)
            .saturating_add(manager_string_allocation(canonical_oid)),
        ManagerPhase::PreparingProposal { proposal_id } => manager_string_allocation(proposal_id),
        ManagerPhase::RebasingProposal {
            proposal_id,
            onto_oid,
        } => manager_string_allocation(proposal_id)
            .saturating_add(manager_string_allocation(onto_oid)),
        ManagerPhase::MergingProposal {
            proposal_id,
            into_oid,
        } => manager_string_allocation(proposal_id)
            .saturating_add(manager_string_allocation(into_oid)),
        ManagerPhase::RepairingInChat {
            operation_id,
            proposal_id,
            base_oid,
            incoming_oid,
            validation_output_path,
            instruction_id,
            notice,
            repair_chat,
            ..
        } => manager_string_allocation(operation_id)
            .saturating_add(manager_optional_string_allocation(proposal_id.as_ref()))
            .saturating_add(manager_string_allocation(base_oid))
            .saturating_add(manager_optional_string_allocation(incoming_oid.as_ref()))
            .saturating_add(manager_optional_path_allocation(
                validation_output_path.as_ref(),
            ))
            .saturating_add(manager_optional_string_allocation(instruction_id.as_ref()))
            .saturating_add(manager_optional_string_allocation(notice.as_ref()))
            .saturating_add(
                repair_chat
                    .as_ref()
                    .map_or(0, manager_repair_chat_allocation),
            ),
        ManagerPhase::AwaitingRepairApproval {
            operation_id,
            repaired_oid,
        } => manager_string_allocation(operation_id)
            .saturating_add(manager_string_allocation(repaired_oid)),
        ManagerPhase::AwaitingUnexpectedRepairDecision {
            operation_id,
            before_oid,
            repaired_oid,
            diff_sha256,
            broker_paths,
            acceptance_paths,
            patch_path,
            validation_output_path,
        } => manager_string_allocation(operation_id)
            .saturating_add(manager_string_allocation(before_oid))
            .saturating_add(manager_string_allocation(repaired_oid))
            .saturating_add(manager_string_allocation(diff_sha256))
            .saturating_add(manager_string_vec_allocation(broker_paths))
            .saturating_add(manager_string_vec_allocation(acceptance_paths))
            .saturating_add(manager_path_allocation(patch_path))
            .saturating_add(manager_optional_path_allocation(
                validation_output_path.as_ref(),
            )),
        ManagerPhase::Validating {
            oid, output_path, ..
        } => manager_string_allocation(oid).saturating_add(manager_path_allocation(output_path)),
        ManagerPhase::WaitingForValidationPrerequisite {
            oid,
            reason,
            output_path,
        } => manager_string_allocation(oid)
            .saturating_add(manager_string_allocation(reason))
            .saturating_add(manager_path_allocation(output_path)),
        ManagerPhase::WaitingForRepairCapacity {
            operation_id,
            reason,
            ..
        } => manager_string_allocation(operation_id)
            .saturating_add(manager_string_allocation(reason)),
        ManagerPhase::WaitingForRetryableOperation {
            proposal_id,
            oid,
            reason,
            ..
        } => manager_optional_string_allocation(proposal_id.as_ref())
            .saturating_add(manager_string_allocation(oid))
            .saturating_add(manager_string_allocation(reason)),
        ManagerPhase::WaitingForCleanCheckout { integration_oid }
        | ManagerPhase::ReadyToLand { integration_oid } => {
            manager_string_allocation(integration_oid)
        }
        ManagerPhase::Landing {
            expected_canonical_oid,
            integration_oid,
        } => manager_string_allocation(expected_canonical_oid)
            .saturating_add(manager_string_allocation(integration_oid)),
        ManagerPhase::PublishingCanonical { oid } => manager_string_allocation(oid),
        ManagerPhase::Paused { reason } => manager_string_allocation(reason),
        ManagerPhase::Blocked { reason, recovery } => {
            manager_string_allocation(reason).saturating_add(manager_string_allocation(recovery))
        }
    }
}

pub fn manager_repair_chat_allocation(binding: &RepairChatBinding) -> usize {
    manager_string_allocation(&binding.chat_id)
        .saturating_add(manager_path_allocation(&binding.worktree))
        .saturating_add(manager_string_allocation(&binding.base_oid))
}

pub fn manager_proposal_allocation(proposal: &ProposalRecord) -> usize {
    manager_string_allocation(&proposal.proposal_id)
        .saturating_add(manager_string_allocation(&proposal.chat_id))
        .saturating_add(manager_string_allocation(&proposal.title))
        .saturating_add(manager_path_allocation(&proposal.worktree))
        .saturating_add(manager_string_allocation(&proposal.base_oid))
        .saturating_add(manager_string_allocation(&proposal.commit_oid))
        .saturating_add(manager_optional_string_allocation(
            proposal.approval_candidate_id.as_ref(),
        ))
        .saturating_add(manager_optional_string_allocation(
            proposal.approval_activation_token.as_ref(),
        ))
        .saturating_add(manager_proposal_status_allocation(&proposal.status))
}

pub fn manager_proposal_status_allocation(status: &ProposalStatus) -> usize {
    match status {
        ProposalStatus::AwaitingApproval
        | ProposalStatus::Queued
        | ProposalStatus::Integrating
        | ProposalStatus::Withdrawn => 0,
        ProposalStatus::Conflict {
            operation_id,
            integration_oid,
            notice,
            repositories,
        } => manager_string_allocation(operation_id)
            .saturating_add(manager_string_allocation(integration_oid))
            .saturating_add(manager_optional_string_allocation(notice.as_ref()))
            .saturating_add(repositories.iter().fold(0, |total: usize, commit| {
                total
                    .saturating_add(manager_string_allocation(&commit.name))
                    .saturating_add(manager_string_allocation(&commit.oid))
            })),
        ProposalStatus::AwaitingConflictRepair { operation_id } => {
            manager_string_allocation(operation_id)
        }
        ProposalStatus::AwaitingRepairApproval {
            operation_id,
            repaired_oid,
        } => manager_string_allocation(operation_id)
            .saturating_add(manager_string_allocation(repaired_oid)),
        ProposalStatus::Integrated { integration_oid } => {
            manager_string_allocation(integration_oid)
        }
        ProposalStatus::Landed { canonical_oid } => manager_string_allocation(canonical_oid),
        ProposalStatus::Blocked { reason } => manager_string_allocation(reason),
    }
}

pub fn manager_repair_allocation(repair: &RepairRecord) -> usize {
    manager_string_allocation(&repair.operation_id)
        .saturating_add(manager_optional_string_allocation(
            repair.proposal_id.as_ref(),
        ))
        .saturating_add(manager_string_allocation(&repair.before_oid))
        .saturating_add(manager_string_allocation(&repair.target_oid))
        .saturating_add(manager_optional_string_allocation(
            repair.resulting_oid.as_ref(),
        ))
        .saturating_add(
            repair
                .repair_chat
                .as_ref()
                .map_or(0, manager_repair_chat_allocation),
        )
        .saturating_add(manager_optional_string_allocation(
            repair.instruction_id.as_ref(),
        ))
        .saturating_add(manager_optional_string_allocation(repair.notice.as_ref()))
        .saturating_add(manager_vec_allocation(&repair.exhausted_terminal_models))
        .saturating_add(manager_vec_allocation(
            &repair.unknown_usage_terminal_failures,
        ))
        .saturating_add(
            repair
                .failure
                .as_ref()
                .map_or(0, manager_failure_context_allocation),
        )
}

fn manager_failure_context_allocation(failure: &ValidationFailureContext) -> usize {
    manager_string_allocation(&failure.diagnostics)
        .saturating_add(manager_vec_allocation(&failure.failed_jobs))
        .saturating_add(
            failure
                .failed_jobs
                .iter()
                .map(manager_string_allocation)
                .sum::<usize>(),
        )
        .saturating_add(manager_vec_allocation(&failure.proposals))
        .saturating_add(
            failure
                .proposals
                .iter()
                .map(|proposal| {
                    manager_string_allocation(&proposal.title)
                        .saturating_add(manager_string_allocation(&proposal.chat_id))
                        .saturating_add(manager_string_allocation(&proposal.commit_oid))
                })
                .sum::<usize>(),
        )
}

pub fn manager_activity_allocation(activity: &ActivityStream) -> usize {
    manager_string_allocation(&activity.stream_id)
        .saturating_add(manager_activity_source_allocation(&activity.source))
        .saturating_add(manager_path_allocation(&activity.output_path))
        .saturating_add(manager_vec_allocation(&activity.lines))
        .saturating_add(
            activity
                .lines
                .iter()
                .map(manager_activity_line_allocation)
                .sum::<usize>(),
        )
}

pub fn manager_activity_source_allocation(source: &ActivitySource) -> usize {
    match source {
        ActivitySource::Validation { oid, stage, .. } => {
            manager_string_allocation(oid).saturating_add(manager_string_allocation(stage))
        }
    }
}

pub fn manager_activity_line_allocation(line: &ActivityLine) -> usize {
    manager_string_allocation(&line.text)
}
