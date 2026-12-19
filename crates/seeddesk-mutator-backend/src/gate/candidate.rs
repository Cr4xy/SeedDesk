//! Frozen candidates, authorization, and exact-build readiness.

use crate::localization::text;
use crate::{themed, Color};
use serde::{Deserialize, Serialize};

use crate::gate::artifacts::protected::ProtectedArtifactDirectory;
use crate::gate::artifacts::types::BuildReceipt;
use crate::vm_controller;
use crate::BaseAdvance;
use crate::ChatWorkspace;
use crate::HotReloadEligibility;
use crate::MergeRepairState;
use crate::WorkspaceAssessment;
use anyhow::{bail, ensure, Result};
use seeddesk_core::repository_apps::GateScope;
use seeddesk_workflow::merge_manager_protocol::{ProposalRepository, RepairModel};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrozenCandidate {
    /// The preview identity: a published content ID for a complete generation,
    /// or a revision-and-app-set ID for a direct application preview. A
    /// stable-boundary merge has no preview and therefore no identity here.
    pub candidate_id: Option<String>,
    pub revision_oid: String,
    /// Exact base of the chat-only range at the moment this revision was
    /// prepared. Merges from the base branch advance it.
    pub base_oid: String,
    pub previewed: bool,
    pub activation_token: Option<String>,
    /// Broker build ID for this preview (an asset repo's commit rather than SeedDesk's revision_oid
    /// for asset-repo previews).
    pub activation_build_id: Option<String>,
    pub approved: bool,
    pub proposal_id: Option<String>,
    /// The chat's work in each asset repository, as the gate that accepted the
    /// revision named it: the repositories and commits a proposal carries
    /// beside SeedDesk's.
    pub repositories: Vec<ProposalRepository>,
}

/// Asset-repository commits for a proposal: every worktree with a commit (matching the exact
/// acceptance set and gate base), sorted by repository name.
pub fn proposal_repositories(assessment: &WorkspaceAssessment) -> Vec<ProposalRepository> {
    assessment
        .app_work
        .iter()
        .filter_map(|work| {
            Some(ProposalRepository {
                name: work.repository.clone(),
                worktree: work.path.clone(),
                base_oid: work.base_oid.clone(),
                commit_oid: work.head_oid.clone()?,
            })
        })
        .collect()
}

/// The evidence a proposal approval must recheck immediately before it asks
/// the merge manager to queue the exact revision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CandidateApprovalAuthorization {
    /// A hot-reloadable revision is approved only while the exact preview and
    /// its opaque activation token are still live on the broker, under the
    /// build identity it was activated under.
    Preview {
        controller: PathBuf,
        candidate_id: String,
        activation_token: String,
        build_id: String,
    },
    /// A Markdown-only revision has no preview and its exact receipt records
    /// that acceptance deliberately ran no gate.
    DocumentationAcceptance,
    /// A stable-boundary revision has no preview; the build broker's exact
    /// attestation was checked before the background transaction was started.
    BuildAttestation,
    /// Previewable revision approved without a preview (explicit Shift override or auto-merge);
    /// uses the same broker attestation, but the merge manager records it as unpreviewed.
    ForcedBuildAttestation,
}

/// Candidate control request kind; Shift-clicking Try (or blocked Try) requests merging the exact
/// attested commit without a preview, without bypassing gate acceptance, active-preview approval,
/// or merge eligibility.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateRequest {
    #[default]
    Ordinary,
    /// The held-Shift press of **Merge untested**. Its old spelling,
    /// `unreviewed_merge` on the wire, is what hosts and windows of every
    /// age exchange, so it stays.
    UnreviewedMerge,
    /// Auto-merge without preview for unattended flake-hunt repair chats (revoked if the user
    /// messages the chat) or chats placed in auto-merge mode via the row menu.
    AutomaticMerge,
}

/// Hint appended only when Shift would actually trigger Merge untested; placed in the disabled
/// control's explanation because modifier behavior must be discoverable where the user looks.
pub const UNREVIEWED_MERGE_HINT: &str = "Hold Shift and this control becomes Merge untested: it queues this exact accepted commit for integration without a live preview.";

/// One immutable proposal transaction handed off from the Wayland event
/// callback. Nothing in the worker reads mutable UI state: the result is
/// accepted only if the chat still carries this exact candidate afterwards.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CandidateApprovalRequest {
    pub automatic: bool,
    pub socket_path: PathBuf,
    pub workspace: ChatWorkspace,
    pub model: RepairModel,
    pub title: String,
    pub candidate: FrozenCandidate,
    pub authorization: CandidateApprovalAuthorization,
}

#[derive(Debug)]
pub enum CandidateApprovalFailure {
    PreviewInactive(String),
    Submission(String),
    Approval(String),
}

/// The complete answer from a proposal worker. `proposal_id` survives an
/// approval failure so retrying the button reuses the manager's idempotent
/// submission instead of creating a second proposal.
#[derive(Debug)]
pub struct CandidateApprovalResult {
    pub revision_oid: String,
    pub candidate_id: Option<String>,
    pub activation_token: Option<String>,
    pub proposal_id: Option<String>,
    pub outcome: std::result::Result<(), CandidateApprovalFailure>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuildReadiness {
    Required,
    Ready,
}

/// True if this exact HEAD is already held by the merge manager (approved this session or reported
/// in merge_accepted_revision); both halves are needed across SeedDesk restarts because
/// FrozenCandidate starts with approved: false.
pub fn revision_left_this_chat(
    workspace: &WorkspaceAssessment,
    candidate: Option<&FrozenCandidate>,
    merge_accepted_revision: Option<&str>,
) -> bool {
    !workspace.head_oid.is_empty()
        && (candidate.is_some_and(|candidate| candidate.approved)
            || merge_accepted_revision == Some(workspace.head_oid.as_str()))
}

pub fn candidate_action_for_state(
    chat_ready: bool,
    workspace: &WorkspaceAssessment,
    build_readiness: BuildReadiness,
    candidate: Option<&FrozenCandidate>,
    merge_accepted_revision: Option<&str>,
    merge_repair: Option<MergeRepairState>,
    request: CandidateRequest,
) -> Option<CandidateAction> {
    if !chat_ready {
        return None;
    }
    match merge_repair {
        Some(MergeRepairState::Pending) => {
            return merge_repair_is_ready(workspace, build_readiness)
                .then_some(CandidateAction::UseAsMergeRepair);
        }
        Some(MergeRepairState::Concluded) => return None,
        None => {}
    }
    // Once the merge manager holds this exact commit, suppress chat candidate offers (Cancel merge
    // comes from the manager's queued proposal instead); merge repair must run before this check
    // since it supplies what the manager is waiting for.
    if revision_left_this_chat(workspace, candidate, merge_accepted_revision) {
        return None;
    }
    // A chat's commits in asset repositories are part of its revision like its
    // SeedDesk commit: the merge manager integrates, lands and pushes them,
    // so they are offered exactly what the range they belong to is.
    match workspace.eligibility {
        HotReloadEligibility::HotReloadable => match candidate {
            Some(candidate) if candidate_claims_active_preview(candidate) => {
                Some(CandidateAction::Approve)
            }
            // The person may skip a preview this session could show, and an
            // automatic merge has nobody there to look at one. Either way the
            // gate's attestation of the exact commit is the evidence, so an
            // unbuilt revision is offered nothing.
            _ if build_readiness == BuildReadiness::Ready
                && request != CandidateRequest::Ordinary =>
            {
                Some(CandidateAction::MergeUnreviewed)
            }
            _ if build_readiness == BuildReadiness::Ready => Some(CandidateAction::Try),
            _ => None,
        },
        HotReloadEligibility::DocumentationOnly if build_readiness == BuildReadiness::Ready => {
            Some(CandidateAction::MergeDocumentation)
        }
        HotReloadEligibility::MergeWithoutPreview { .. }
            if build_readiness == BuildReadiness::Ready =>
        {
            Some(CandidateAction::MergeUnreviewed)
        }
        // Unpreviewable ranges have no ordinary offer (never authorize a doomed preview), but
        // Shift/auto-merge can still merge them once the gate has attested this exact commit.
        HotReloadEligibility::PreviewIncompatible { .. }
        | HotReloadEligibility::PreviewUnavailable { .. }
            if request != CandidateRequest::Ordinary
                && build_readiness == BuildReadiness::Ready =>
        {
            Some(CandidateAction::MergeUnreviewed)
        }
        _ => None,
    }
}

/// UI-only explanation for a disabled Try control, intentionally separate from
/// candidate_action_for_state (sole command authorization). Caller passes unreviewed_offer from the
/// actual Shift state so the hint never promises an override that would not act.
pub fn blocked_try_reason_for_state(
    chat_ready: bool,
    workspace: &WorkspaceAssessment,
    build_readiness: BuildReadiness,
    build_in_progress: bool,
    candidate: Option<&FrozenCandidate>,
    merge_repair: Option<MergeRepairState>,
    unreviewed_offer: Option<CandidateAction>,
) -> Option<String> {
    if !chat_ready
        || merge_repair.is_some()
        || candidate.is_some_and(|candidate| {
            candidate.approved || candidate_claims_active_preview(candidate)
        })
    {
        return None;
    }
    let reason = match &workspace.eligibility {
        HotReloadEligibility::HotReloadable if build_readiness == BuildReadiness::Required => {
            Some(check_pending_sentence(build_in_progress).to_owned())
        }
        HotReloadEligibility::DocumentationOnly if build_readiness == BuildReadiness::Required => {
            Some(if build_in_progress {
                "The authoritative check for this exact Markdown-only commit is still running. Wait for it to finish."
                    .to_owned()
            } else {
                "This exact Markdown-only commit has not passed the authoritative check. In this chat, run make check after committing every intended change."
                    .to_owned()
            })
        }
        // A range refused a preview before its gate still needs that gate
        // before held Shift can merge it untested.
        HotReloadEligibility::PreviewUnavailable { reason }
            if build_readiness == BuildReadiness::Required =>
        {
            Some(format!(
                "{reason}. {}",
                check_pending_sentence(build_in_progress)
            ))
        }
        HotReloadEligibility::PreviewUnavailable { reason } => Some(reason.clone()),
        HotReloadEligibility::PreviewIncompatible { candidate, running } => {
            let compatibility = format!(
                "Candidate: desktop API {}, state schema {}. Running SeedDesk: desktop API {}, state schema {}.",
                candidate.api_version,
                candidate.state_schema,
                running.api_version,
                running.state_schema,
            );
            let action = match workspace.base_advance {
                // Handshake mismatch only blocks preview; when the gate has not accepted this
                // commit, tell the user to run/wait for make check so "another build cannot fix the
                // mismatch" isn't misread as "do not run the gate".
                BaseAdvance::Commits(0) => match build_readiness {
                    BuildReadiness::Ready => "This chat already has the current base, so another build cannot fix the mismatch. Use Restart SeedDesk in the Mutator title bar.",
                    BuildReadiness::Required if build_in_progress => "This chat already has the current base, so this build cannot fix the mismatch, and a preview needs Restart SeedDesk in the Mutator title bar. The authoritative check for this exact commit is still running, and merging it without a preview needs that proof: wait for it to finish, and Shift on this control then offers Merge untested.",
                    BuildReadiness::Required => "This chat already has the current base, so another build cannot fix the mismatch, and a preview needs Restart SeedDesk in the Mutator title bar. This exact commit has not passed the authoritative check, and merging it without a preview needs that proof: in this chat, run make check after committing every intended change, and Shift on this control then offers Merge untested.",
                },
                BaseAdvance::Commits(_) => "This chat is behind its current base. Wait while Mutator updates the chat and rebuilds it.",
                BaseAdvance::Unknown => "Wait while Mutator checks and updates this chat. If it already has the current base, use Restart SeedDesk in the title bar.",
            };
            Some(format!("{compatibility} {action}"))
        }
        _ => None,
    };
    // Name the override exactly while the control really offers it. A
    // revision whose gate has not run, and one this chat is about to leave
    // behind, keep their plain explanation and promise nothing.
    reason.map(|reason| match unreviewed_offer {
        Some(_) => format!("{reason} {UNREVIEWED_MERGE_HINT}"),
        None => reason,
    })
}

fn check_pending_sentence(build_in_progress: bool) -> &'static str {
    if build_in_progress {
        "The authoritative check for this exact commit is still running. Wait for it to finish."
    } else {
        "This exact commit has not passed the authoritative check. In this chat, run make check after committing every intended change."
    }
}

/// Handing a repair back activates no preview: a desktop handshake mismatch
/// with the running session cannot prevent integration of its accepted commit.
pub fn merge_repair_is_ready(
    workspace: &WorkspaceAssessment,
    build_readiness: BuildReadiness,
) -> bool {
    build_readiness == BuildReadiness::Ready
        && !workspace.dirty
        && !workspace.head_oid.is_empty()
        && matches!(
            workspace.eligibility,
            HotReloadEligibility::NoChanges
                | HotReloadEligibility::DocumentationOnly
                | HotReloadEligibility::HotReloadable
                | HotReloadEligibility::PreviewIncompatible { .. }
                | HotReloadEligibility::PreviewUnavailable { .. }
                | HotReloadEligibility::MergeWithoutPreview { .. }
        )
}

/// True while this candidate claims its preview is active on the broker (authorizes Approve); a
/// missing activation_token means the preview was released (e.g. Super+W) so Try is offered again.
pub fn candidate_claims_active_preview(candidate: &FrozenCandidate) -> bool {
    candidate.previewed && candidate.activation_token.is_some()
}

/// Drop the local claim that this chat's preview is loaded. The published
/// candidate ID stays so the next Try can reactivate without republishing.
pub fn release_preview_activation(candidate: &mut FrozenCandidate) {
    if let Some(id) = &candidate.candidate_id {
        crate::gate::theme_preview::teardown(id);
    }
    candidate.previewed = false;
    candidate.activation_token = None;
    candidate.activation_build_id = None;
}

/// Clearing proposal_id is required because addressing a withdrawn proposal ID makes cancellation
/// permanent.
pub fn release_merge_approval(candidate: &mut FrozenCandidate) {
    candidate.approved = false;
    candidate.proposal_id = None;
}

pub fn inspect_build_readiness(
    workspace: &ChatWorkspace,
    head_oid: &str,
    attestation: Option<&BuildReceipt>,
) -> BuildReadiness {
    if attestation.is_some_and(|attestation| {
        validate_attested_build(workspace, head_oid, attestation).is_ok()
    }) {
        BuildReadiness::Ready
    } else {
        BuildReadiness::Required
    }
}

/// True when the gate built a full desktop generation rather than an app-registry preview
/// (!scope.is_apps()); app-only proofs can still become bootable by composing over the canonical VM
/// baseline in accepted_proof_is_bootable.
pub fn gate_left_a_bootable_generation(scope: &GateScope) -> bool {
    !scope.is_apps()
}

/// Whether a guest can boot this accepted proof. A complete generation whose
/// gate deferred its runtime holds no runtime until a Build preview froze one
/// beside it, so only the files then say so.
pub fn accepted_proof_is_bootable(
    receipt: &BuildReceipt,
    protected: &ProtectedArtifactDirectory,
) -> bool {
    (!receipt.runtime_deferred
        && receipt
            .gate_scope()
            .is_some_and(gate_left_a_bootable_generation))
        || vm_controller::artifact_names(&protected.pinned_path()).is_ok()
}

pub fn validate_attested_build(
    workspace: &ChatWorkspace,
    expected_head: &str,
    attestation: &BuildReceipt,
) -> Result<BuildReceipt> {
    if attestation.head_oid != expected_head {
        bail!(
            "the trusted Mutator build was {}, not exact committed revision {expected_head}; run make check after the final commit",
            attestation.head_oid
        );
    }
    if attestation.repositories != app_worktree_heads(workspace)? {
        bail!(
            "the trusted Mutator build was for other commits in this chat's asset repository worktrees; run make check after the final commit"
        );
    }
    let key = crate::desktop_protocol_compatibility_at(
        &workspace.canonical_root,
        &attestation.runtime_head_oid,
    )?
    .contract_key;
    ensure!(
        key.is_none_or(|expected| attestation
            .contract_key
            .is_none_or(|claimed| claimed == expected)),
        "accepted receipt desktop contract key disagrees with its runtime source"
    );
    // An unsupported algorithm cannot invalidate a trusted acceptance: its
    // key is metadata, while preview compatibility is assessed independently.
    Ok(attestation
        .clone()
        .with_contract_key(key.or(attestation.contract_key)))
}

/// The commit each of the chat's asset repository worktrees stands on now, by
/// repository and sorted by name, as an acceptance records them
/// ([`crate::app_heads_by_repository`]).
pub fn app_worktree_heads(workspace: &ChatWorkspace) -> Result<Vec<(String, String)>> {
    let heads = workspace
        .app_worktrees
        .iter()
        .map(|worktree| {
            Ok((
                worktree.repository.clone(),
                worktree.reading_git()?.head_if_born()?,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(crate::app_heads_by_repository(heads))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum CandidateAction {
    Try,
    Approve,
    MergeDocumentation,
    /// Labelled **Merge untested**: the exact accepted commit is merged
    /// without a live preview. The variant keeps its old spelling because
    /// it is the value a host and a window of any age exchange.
    MergeUnreviewed,
    UseAsMergeRepair,
    CancelMerge,
    /// Approves Keep Going work already handed to the Merge Manager (crate::keep_going); offered
    /// from the host's kept submission, never as a candidate.
    MergeSubmitted,
}

impl CandidateAction {
    pub fn label(self) -> &'static str {
        match self {
            CandidateAction::Try => text("Try this version"),
            CandidateAction::Approve => text("Approve & merge"),
            CandidateAction::MergeDocumentation => text("Merge documentation"),
            CandidateAction::MergeUnreviewed => text("Merge untested"),
            CandidateAction::UseAsMergeRepair => text("Use as merge repair"),
            CandidateAction::CancelMerge => text("Cancel merge"),
            CandidateAction::MergeSubmitted => text("Merge submitted work"),
        }
    }

    pub fn color(self) -> Color {
        match self {
            CandidateAction::Try => themed(|palette| palette.button.action),
            CandidateAction::Approve => themed(|palette| palette.header.merge),
            CandidateAction::MergeDocumentation => themed(|palette| palette.header.merge),
            CandidateAction::MergeUnreviewed => themed(|palette| palette.header.merge_untested),
            CandidateAction::UseAsMergeRepair => themed(|palette| palette.header.merge_repair),
            CandidateAction::CancelMerge => themed(|palette| palette.header.cancel_merge),
            CandidateAction::MergeSubmitted => themed(|palette| palette.header.merge),
        }
    }
}
