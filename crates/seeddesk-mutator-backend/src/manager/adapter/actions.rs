use super::super::presentation::chat_identity_in_proposal;
use super::transport::{candidate_manager_round_trip, manager_round_trip};
use crate::{
    confirm_preview_active, CandidateApprovalAuthorization, CandidateApprovalFailure,
    CandidateApprovalRequest, CandidateApprovalResult, ChatWorkspace, WorkspaceAssessment,
};
use anyhow::{bail, ensure, Context, Result};
use seeddesk_workflow::merge_manager_protocol::{
    DependencyApprovalKind, ManagerAction, ManagerRequest, ManagerResponse, ManagerSnapshot,
    ProposalStatus, RepairStatus, RepositoryCommit, RepositoryWorktree,
};
use std::path::Path;

pub fn submit_proposal(
    request: &CandidateApprovalRequest,
    hot_reloadable: bool,
    documentation_only: bool,
) -> Result<String> {
    let workspace = &request.workspace;
    let candidate = &request.candidate;
    let model = request.model;
    let submitted = candidate_manager_round_trip(
        &request.socket_path,
        &ManagerRequest::Act {
            action: ManagerAction::SubmitProposal {
                automatic: request.automatic,
                // Use branch-embedded UUID rather than per-process numeric ID as stable idempotency
                // key.
                chat_id: proposal_chat_id(workspace),
                backend: model
                    .backend()
                    .map(seeddesk_workflow::merge_manager_protocol::RecordedRepairBackend::from)
                    .context("a new proposal must name an active repair model")?,
                model,
                title: request.title.clone(),
                // A chat without a SeedDesk worktree gates its app work in its
                // gate checkout, which stands on the SeedDesk commit named.
                worktree: workspace.gated_checkout_path(),
                base_oid: candidate.base_oid.clone(),
                commit_oid: candidate.revision_oid.clone(),
                hot_reloadable,
                documentation_only,
                repositories: candidate.repositories.clone(),
            },
        },
    )?;
    let proposal_id = match submitted {
        ManagerResponse::ActionAccepted {
            proposal_id: Some(proposal_id),
            ..
        } => proposal_id,
        _ => bail!("merge manager accepted proposal without returning proposal_id"),
    };
    Ok(proposal_id)
}

pub fn proposal_chat_id(workspace: &ChatWorkspace) -> String {
    workspace.branch.clone()
}

/// Every `(chat identity, canonical OID)` pair the manager reports as landed:
/// the chats whose proposed work is now part of the canonical checkout.
pub fn landed_chat_identities(snapshot: &ManagerSnapshot) -> Vec<(&str, &str)> {
    snapshot
        .proposals
        .iter()
        .filter_map(|proposal| {
            let ProposalStatus::Landed { canonical_oid } = &proposal.status else {
                return None;
            };
            let identity = chat_identity_in_proposal(&proposal.chat_id)?;
            Some((identity, canonical_oid.as_str()))
        })
        .collect()
}

/// Whether no repair the manager has bound to the chat `identity` still
/// awaits a result from it, so the chat has nothing to hand back.
pub fn merge_repair_concluded(snapshot: &ManagerSnapshot, identity: &str) -> bool {
    !snapshot.repairs.iter().any(|repair| {
        matches!(
            repair.status,
            RepairStatus::AwaitingEdits | RepairStatus::AwaitingDecision
        ) && repair
            .repair_chat
            .as_ref()
            .is_some_and(|binding| chat_identity_in_proposal(&binding.chat_id) == Some(identity))
    })
}

pub fn approve_proposal(
    socket_path: &Path,
    proposal_id: &str,
    expected_commit_oid: &str,
    expected_candidate_id: &str,
    activation_token: &str,
) -> Result<()> {
    let response = candidate_manager_round_trip(
        socket_path,
        &ManagerRequest::Act {
            action: ManagerAction::ApproveProposal {
                proposal_id: proposal_id.to_owned(),
                expected_commit_oid: expected_commit_oid.to_owned(),
                expected_candidate_id: expected_candidate_id.to_owned(),
                activation_token: activation_token.to_owned(),
            },
        },
    )?;
    if !matches!(response, ManagerResponse::ActionAccepted { .. }) {
        bail!("merge manager returned an unexpected approval response");
    }
    Ok(())
}

pub fn approve_stable_proposal(
    socket_path: &Path,
    proposal_id: &str,
    expected_commit_oid: &str,
) -> Result<()> {
    let response = candidate_manager_round_trip(
        socket_path,
        &ManagerRequest::Act {
            action: ManagerAction::ApproveStableProposal {
                proposal_id: proposal_id.to_owned(),
                expected_commit_oid: expected_commit_oid.to_owned(),
            },
        },
    )?;
    if !matches!(response, ManagerResponse::ActionAccepted { .. }) {
        bail!("merge manager returned an unexpected approval response");
    }
    Ok(())
}

/// Approves a previewable proposal without a preview when a desktop handshake mismatch prevents
/// preview activation; binds to `expected_commit_oid` alone and records it as unreviewed.
pub fn approve_unreviewed_proposal(
    socket_path: &Path,
    proposal_id: &str,
    expected_commit_oid: &str,
) -> Result<()> {
    let response = candidate_manager_round_trip(
        socket_path,
        &ManagerRequest::Act {
            action: ManagerAction::ApproveUnreviewedProposal {
                proposal_id: proposal_id.to_owned(),
                expected_commit_oid: expected_commit_oid.to_owned(),
            },
        },
    )?;
    if !matches!(response, ManagerResponse::ActionAccepted { .. }) {
        bail!("merge manager returned an unexpected response to an approval without a preview");
    }
    Ok(())
}

pub fn approve_documentation_proposal(
    socket_path: &Path,
    proposal_id: &str,
    expected_commit_oid: &str,
) -> Result<()> {
    let response = candidate_manager_round_trip(
        socket_path,
        &ManagerRequest::Act {
            action: ManagerAction::ApproveDocumentationProposal {
                proposal_id: proposal_id.to_owned(),
                expected_commit_oid: expected_commit_oid.to_owned(),
            },
        },
    )?;
    if !matches!(response, ManagerResponse::ActionAccepted { .. }) {
        bail!("merge manager returned an unexpected documentation approval response");
    }
    Ok(())
}

/// Take back one proposal that is still only queued. The manager refuses
/// this once the work has entered the merge area.
pub fn withdraw_proposal(socket_path: &Path, proposal_id: &str) -> Result<()> {
    let response = manager_round_trip(
        socket_path,
        &ManagerRequest::Act {
            action: ManagerAction::WithdrawProposal {
                proposal_id: proposal_id.to_owned(),
            },
        },
    )?;
    if !matches!(response, ManagerResponse::ActionAccepted { .. }) {
        bail!("merge manager returned an unexpected response to cancelling the queued merge");
    }
    Ok(())
}

/// Run off the Wayland event loop so controller/manager IPC does not stall frame servicing.
pub fn complete_candidate_approval(request: CandidateApprovalRequest) -> CandidateApprovalResult {
    // Must be true for ForcedBuildAttestation too: manager classifies the range itself and rejects
    // mismatch.
    let hot_reloadable = matches!(
        &request.authorization,
        CandidateApprovalAuthorization::Preview { .. }
            | CandidateApprovalAuthorization::ForcedBuildAttestation
    );
    let documentation_only = matches!(
        &request.authorization,
        CandidateApprovalAuthorization::DocumentationAcceptance
    );
    let revision_oid = request.candidate.revision_oid.clone();
    let candidate_id = request.candidate.candidate_id.clone();
    let activation_token = request.candidate.activation_token.clone();
    let mut proposal_id = request.candidate.proposal_id.clone();

    let outcome = (|| {
        // The build the preview was activated under, which for the apps of
        // one asset repository alone is that repository's commit, not the
        // SeedDesk commit the proposal is named by.
        if let CandidateApprovalAuthorization::Preview {
            controller,
            candidate_id,
            activation_token,
            build_id,
        } = &request.authorization
        {
            confirm_preview_active(controller, candidate_id, build_id, activation_token)
                .map_err(|error| CandidateApprovalFailure::PreviewInactive(format!("{error:#}")))?;
        }

        if proposal_id.is_none() {
            proposal_id = Some(
                submit_proposal(&request, hot_reloadable, documentation_only)
                    .map_err(|error| CandidateApprovalFailure::Submission(format!("{error:#}")))?,
            );
        }
        let Some(submitted) = proposal_id.as_deref() else {
            return Err(CandidateApprovalFailure::Submission(
                "the merge manager accepted a submission without a proposal ID".to_owned(),
            ));
        };
        if request.automatic {
            return candidate_manager_round_trip(
                &request.socket_path,
                &ManagerRequest::Act {
                    action: ManagerAction::ApproveAutomaticProposal {
                        proposal_id: submitted.to_owned(),
                        expected_commit_oid: revision_oid.clone(),
                        expected_candidate_id: if matches!(
                            &request.authorization,
                            CandidateApprovalAuthorization::Preview { .. }
                        ) {
                            candidate_id.clone()
                        } else {
                            None
                        },
                        activation_token: if matches!(
                            &request.authorization,
                            CandidateApprovalAuthorization::Preview { .. }
                        ) {
                            activation_token.clone()
                        } else {
                            None
                        },
                    },
                },
            )
            .map(|_| ())
            .map_err(|error| CandidateApprovalFailure::Approval(format!("{error:#}")));
        }
        match &request.authorization {
            CandidateApprovalAuthorization::Preview {
                candidate_id,
                activation_token,
                ..
            } => approve_proposal(
                &request.socket_path,
                submitted,
                &revision_oid,
                candidate_id,
                activation_token,
            ),
            CandidateApprovalAuthorization::BuildAttestation => {
                approve_stable_proposal(&request.socket_path, submitted, &revision_oid)
            }
            CandidateApprovalAuthorization::ForcedBuildAttestation => {
                approve_unreviewed_proposal(&request.socket_path, submitted, &revision_oid)
            }
            CandidateApprovalAuthorization::DocumentationAcceptance => {
                approve_documentation_proposal(&request.socket_path, submitted, &revision_oid)
            }
        }
        .map_err(|error| CandidateApprovalFailure::Approval(format!("{error:#}")))
    })();

    CandidateApprovalResult {
        revision_oid,
        candidate_id,
        activation_token,
        proposal_id,
        outcome,
    }
}

pub fn accept_unexpected_repair_decision(
    socket_path: &Path,
    operation_id: &str,
    diff_sha256: &str,
) -> Result<()> {
    let response = manager_round_trip(
        socket_path,
        &ManagerRequest::Act {
            action: ManagerAction::AcceptUnexpectedRepair {
                operation_id: operation_id.to_owned(),
                expected_diff_sha256: diff_sha256.to_owned(),
            },
        },
    )?;
    if !matches!(response, ManagerResponse::ActionAccepted { .. }) {
        bail!("merge manager returned an unexpected repair-decision response");
    }
    Ok(())
}

/// Stops the exact validation run `(oid, attempt)` from the UI snapshot; the manager rejects stale
/// presses rather than cancelling a newer replacement run.
pub fn stop_manager_validation(socket_path: &Path, oid: &str, attempt: u32) -> Result<()> {
    let response = manager_round_trip(
        socket_path,
        &ManagerRequest::Act {
            action: ManagerAction::CancelValidation {
                expected_oid: oid.to_owned(),
                expected_attempt: attempt,
            },
        },
    )?;
    if !matches!(response, ManagerResponse::ActionAccepted { .. }) {
        bail!("merge manager returned an unexpected response to stopping its gate");
    }
    Ok(())
}

pub fn register_merge_repair_chat(
    socket_path: &Path,
    operation_id: &str,
    branch: &str,
    worktree: &Path,
    base_oid: &str,
    repositories: Vec<RepositoryWorktree>,
) -> Result<()> {
    let response = manager_round_trip(
        socket_path,
        &ManagerRequest::Act {
            action: ManagerAction::RegisterRepairChat {
                operation_id: operation_id.to_owned(),
                chat_id: branch.to_owned(),
                worktree: worktree.to_path_buf(),
                base_oid: base_oid.to_owned(),
                repositories,
            },
        },
    )?;
    if !matches!(response, ManagerResponse::ActionAccepted { .. }) {
        bail!("merge manager returned an unexpected repair-chat registration response");
    }
    Ok(())
}

pub fn accept_merge_repair_chat(
    socket_path: &Path,
    operation_id: &str,
    workspace: &ChatWorkspace,
    workspace_assessment: &WorkspaceAssessment,
    repaired_oid: &str,
) -> Result<()> {
    let response = manager_round_trip(
        socket_path,
        &ManagerRequest::Act {
            action: ManagerAction::AcceptRepairChat {
                operation_id: operation_id.to_owned(),
                chat_id: proposal_chat_id(workspace),
                expected_repaired_oid: repaired_oid.to_owned(),
                // The repair chat's gate accepted these with SeedDesk's
                // commit: the exact set its result is.
                expected_repositories: workspace_assessment
                    .app_heads()
                    .into_iter()
                    .map(|(name, oid)| RepositoryCommit { name, oid })
                    .collect(),
            },
        },
    )?;
    if !matches!(response, ManagerResponse::ActionAccepted { .. }) {
        bail!("merge manager returned an unexpected repair-chat adoption response");
    }
    Ok(())
}

/// Submits a chat's gated conflict resolution for `operation_id` back to `proposal_id`; returns
/// whether it was re-queued, returned to the chat with a reason, or stopped (on error, nothing was
/// accepted).
pub fn hand_back_conflict_resolution(
    socket_path: &Path,
    proposal_id: &str,
    operation_id: &str,
    chat_id: &str,
    commit_oid: Option<&str>,
    repositories: Vec<RepositoryCommit>,
) -> Result<String> {
    let response = manager_round_trip(
        socket_path,
        &ManagerRequest::Act {
            action: ManagerAction::HandBackConflictResolution {
                proposal_id: proposal_id.to_owned(),
                operation_id: operation_id.to_owned(),
                chat_id: chat_id.to_owned(),
                expected_commit_oid: commit_oid.map(ToOwned::to_owned),
                expected_repositories: repositories,
            },
        },
    )?;
    match response {
        ManagerResponse::ActionAccepted { message, .. } => Ok(message),
        _ => bail!("merge manager returned an unexpected answer to a conflict hand-back"),
    }
}

/// Tell the manager that the model its instruction `instruction_id` named
/// came to rest in the repair chat without handing back a result, so the
/// repair moves on to the next model in the same chat.
pub fn end_merge_repair_attempt(
    socket_path: &Path,
    operation_id: &str,
    chat_id: &str,
    instruction_id: &str,
) -> Result<()> {
    let response = manager_round_trip(
        socket_path,
        &ManagerRequest::Act {
            action: ManagerAction::RepairChatAttemptEnded {
                operation_id: operation_id.to_owned(),
                chat_id: chat_id.to_owned(),
                instruction_id: instruction_id.to_owned(),
            },
        },
    )?;
    if !matches!(response, ManagerResponse::ActionAccepted { .. }) {
        bail!("merge manager returned an unexpected answer to an ended repair attempt");
    }
    Ok(())
}

/// Report the host's typed refusal without replacing the repair instruction.
pub fn report_merge_repair_provider_refused(
    socket_path: &Path,
    operation_id: &str,
    chat_id: &str,
    instruction_id: &str,
) -> Result<()> {
    let response = manager_round_trip(
        socket_path,
        &ManagerRequest::Act {
            action: ManagerAction::RepairProviderRefused {
                operation_id: operation_id.to_owned(),
                chat_id: chat_id.to_owned(),
                instruction_id: instruction_id.to_owned(),
            },
        },
    )?;
    ensure!(
        matches!(response, ManagerResponse::ActionAccepted { .. }),
        "merge manager refused the provider refusal report"
    );
    Ok(())
}

/// Record the person's approval for one exact dependency release currently
/// asked by the Merge Manager for `commit_oid`.
#[allow(clippy::too_many_arguments)]
pub fn approve_dependency_release(
    socket_path: &Path,
    commit_oid: &str,
    kind: DependencyApprovalKind,
    ecosystem: &str,
    name: &str,
    version: &str,
    sha256: &str,
    criteria: Option<&str>,
) -> Result<()> {
    let response = manager_round_trip(
        socket_path,
        &ManagerRequest::Act {
            action: ManagerAction::ApproveDependencyRelease {
                expected_commit_oid: commit_oid.to_owned(),
                kind,
                ecosystem: ecosystem.to_owned(),
                name: name.to_owned(),
                version: version.to_owned(),
                sha256: sha256.to_owned(),
                criteria: criteria.map(ToOwned::to_owned),
            },
        },
    )?;
    ensure!(
        matches!(response, ManagerResponse::ActionAccepted { .. }),
        "merge manager returned an unexpected dependency-approval response"
    );
    Ok(())
}

/// Decline landing `commit_oid` over unapproved dependencies and open a
/// Merge Manager repair chat for the person to edit it.
pub fn decline_dependency_landing(socket_path: &Path, commit_oid: &str) -> Result<()> {
    let response = manager_round_trip(
        socket_path,
        &ManagerRequest::Act {
            action: ManagerAction::DeclineDependencyLanding {
                expected_commit_oid: commit_oid.to_owned(),
            },
        },
    )?;
    ensure!(
        matches!(response, ManagerResponse::ActionAccepted { .. }),
        "merge manager returned an unexpected dependency-decline response"
    );
    Ok(())
}
