//! Approves only the host-recorded bundle and exact commits (never conversation content),
//! re-verifying on press that the repo status and approvals still offer that commit; outcomes show
//! in state and only refusals/failures use notice colors. Approves app capabilities only; theme
//! permissions remain a separate Settings decision.

use super::*;
use crate::quarantine::{
    approve_external_asset_repo_commit, ApproveExternalAssetRepoCommitRequest,
    ExternalAssetRepoApproval, ExternalAssetRepoApprovalRefusal,
};
use crate::ui::view::panels_localization::format as panel_format;
use crate::ui::view::quarantine::QuarantineApproveModel;
use seeddesk_asset_repositories::RepositoryName;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum QuarantineApprovalState {
    Approving,
    Approved,
    Refused(ExternalAssetRepoApprovalRefusal),
    Failed(String),
}

impl QuarantineApprovalState {
    /// Whether another press would only repeat what this one did.
    fn settled(&self) -> bool {
        matches!(
            self,
            Self::Approving
                | Self::Approved
                | Self::Refused(ExternalAssetRepoApprovalRefusal::AlreadyApproved)
        )
    }
}

fn reviewed(entry: &ChatEntry) -> Option<(&str, &crate::quarantine::AssetRepositoryFactSheet)> {
    let identity = entry.quarantine()?;
    let snapshot = entry.quarantine_snapshot()?;
    if snapshot.unreadable {
        return None;
    }
    let record = identity.record().or(snapshot.record.as_ref())?;
    if !matches!(record.source, QuarantineSource::ExternalBundle { .. }) {
        return None;
    }
    let asset = snapshot.fact_sheet.as_ref()?.asset_repository.as_ref()?;
    Some((record.bundle_id.as_str(), asset))
}

/// Bind the approval gesture to the reviewed bundle, repository and
/// exact pair of commits. No theme permission can travel with the press.
pub(crate) fn approval_request(entry: &ChatEntry) -> Option<ApproveExternalAssetRepoCommitRequest> {
    let (bundle_id, asset) = reviewed(entry)?;
    Some(ApproveExternalAssetRepoCommitRequest {
        bundle_id: bundle_id.to_owned(),
        repository: RepositoryName::parse(&asset.repository).ok()?,
        base_commit: asset.base_commit.clone(),
        candidate_commit: asset.candidate_commit.clone(),
    })
}

fn refusal_key(refusal: ExternalAssetRepoApprovalRefusal) -> &'static str {
    use ExternalAssetRepoApprovalRefusal as Refusal;
    match refusal {
        Refusal::ReviewUnreadable => "quarantine.approve.refused.review",
        Refusal::StateUnreadable => "quarantine.approve.refused.state",
        Refusal::NotExternal => "quarantine.approve.refused.not_external",
        Refusal::HistoryRewritten => "quarantine.approve.refused.history",
        Refusal::ApprovalsUnreadable => "quarantine.approve.refused.approvals",
        Refusal::ProgramsUnreadable => "quarantine.approve.refused.programs",
        Refusal::AlreadyApproved => "quarantine.approve.already",
        Refusal::ApprovedCommitMoved => "quarantine.approve.refused.moved",
        Refusal::ProfileProblems => "quarantine.approve.refused.problems",
        Refusal::NotDescendant => "quarantine.approve.refused.not_descendant",
    }
}

pub(crate) fn approve_model(
    request: &ApproveExternalAssetRepoCommitRequest,
    state: Option<&QuarantineApprovalState>,
) -> QuarantineApproveModel {
    let label = panel_text(if request.base_commit.is_some() {
        "quarantine.approve.update"
    } else {
        "quarantine.approve.first"
    })
    .to_owned();
    let outcome = state.map(|state| match state {
        QuarantineApprovalState::Approving => (
            panel_text("quarantine.approve.running").to_owned(),
            QuarantineTone::Dim,
        ),
        QuarantineApprovalState::Approved => (
            panel_text("quarantine.approve.approved").to_owned(),
            QuarantineTone::Good,
        ),
        QuarantineApprovalState::Refused(ExternalAssetRepoApprovalRefusal::AlreadyApproved) => (
            panel_text("quarantine.approve.already").to_owned(),
            QuarantineTone::Plain,
        ),
        QuarantineApprovalState::Refused(refusal) => (
            panel_text(refusal_key(*refusal)).to_owned(),
            QuarantineTone::Alarm,
        ),
        QuarantineApprovalState::Failed(error) => (
            panel_format("quarantine.approve.failed", &[("error", &shown(error))]),
            QuarantineTone::Alarm,
        ),
    });
    QuarantineApproveModel {
        label,
        enabled: !state.is_some_and(QuarantineApprovalState::settled),
        outcome,
    }
}

impl Mutator {
    pub(crate) fn quarantine_approval(&self, bundle_id: &str) -> Option<&QuarantineApprovalState> {
        self.quarantine_approvals.get(bundle_id)
    }

    pub(crate) fn quarantine_approve_model(
        &self,
        entry: &ChatEntry,
    ) -> Option<QuarantineApproveModel> {
        let request = approval_request(entry)?;
        Some(approve_model(
            &request,
            self.quarantine_approval(&request.bundle_id),
        ))
    }

    /// Approve the commit the open External repository review read, off the
    /// window's thread, and say on the card what came of it.
    pub(crate) fn press_quarantine_approve(&mut self) {
        let Some(request) = self.active_entry().and_then(approval_request) else {
            return;
        };
        if self
            .quarantine_approval(&request.bundle_id)
            .is_some_and(QuarantineApprovalState::settled)
        {
            return;
        }
        let bundle_id = request.bundle_id.clone();
        self.quarantine_approvals
            .insert(bundle_id.clone(), QuarantineApprovalState::Approving);
        let _ = diagnostic_line(format!(
            "mutator_quarantine_approve_pressed bundle={bundle_id} update={}\n",
            request.base_commit.is_some()
        ));
        let canonical_root = self.project_root.clone();
        let answered = bundle_id.clone();
        let queued = self.filesystem(
            format!("quarantine-approve:{bundle_id}"),
            crate::frontend::filesystem::ProgressLabel::silent(),
            move || {
                let Some(locations) = crate::workspace::asset_repository_locations() else {
                    return Ok(ExternalAssetRepoApproval::Refused(
                        ExternalAssetRepoApprovalRefusal::StateUnreadable,
                    ));
                };
                approve_external_asset_repo_commit(
                    &canonical_root,
                    &locations,
                    &request,
                    seeddesk_core::clock::wall_unix_millis(),
                )
                .map_err(|error| format!("{error:#}"))
            },
            move |window, outcome: Result<ExternalAssetRepoApproval, String>| {
                let state = match outcome {
                    Ok(ExternalAssetRepoApproval::Approved { .. }) => {
                        QuarantineApprovalState::Approved
                    }
                    Ok(ExternalAssetRepoApproval::Refused(refusal)) => {
                        QuarantineApprovalState::Refused(refusal)
                    }
                    Err(error) => QuarantineApprovalState::Failed(error),
                };
                let _ = diagnostic_line(format!(
                    "mutator_quarantine_approve_answered bundle={answered} outcome={:?}\n",
                    match &state {
                        QuarantineApprovalState::Approved => "approved".to_owned(),
                        QuarantineApprovalState::Refused(refusal) => format!("{refusal:?}"),
                        QuarantineApprovalState::Failed(_) => "failed".to_owned(),
                        QuarantineApprovalState::Approving => "approving".to_owned(),
                    }
                ));
                window.quarantine_approvals.insert(answered, state);
                window.frames.invalidate();
            },
        );
        if let Err(error) = queued {
            self.quarantine_approvals.insert(
                bundle_id,
                QuarantineApprovalState::Failed(format!("{error:#}")),
            );
        }
        self.frames.invalidate();
    }
}
