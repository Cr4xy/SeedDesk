use seeddesk_mutator_locale::panels::{format as panel_format, text as panel_text};
use std::collections::BTreeMap;

use seeddesk_workflow::merge_manager_protocol::{
    ManagerPhase, ManagerSnapshot, ProposalRecord, ProposalStatus, RepairChatBinding, RepairStatus,
};

/// Extracts the 32-hex store identity from a `mutator/<identity>/chat-<n>` `chat_id`, recovering
/// the submitting chat across windows.
pub fn chat_identity_in_proposal(chat_id: &str) -> Option<&str> {
    let rest = chat_id.strip_prefix("mutator/")?;
    let (identity, chat) = rest.split_once('/')?;
    let hex = identity.len() == 32
        && identity
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    let number = chat.strip_prefix("chat-")?;
    (hex && !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()))
        .then_some(identity)
}

pub fn proposal_merge_still_pending(status: &ProposalStatus) -> bool {
    proposal_merge_is_conflicted(status)
        || proposal_merge_awaits_integration(status)
        || proposal_merge_is_integrated(status)
}

/// Whether Git returned this proposal to its originating chat. It remains
/// accepted manager work, but unlike Queued it is being edited concurrently
/// in that chat rather than waiting for the integration scratch checkout.
pub fn proposal_merge_is_conflicted(status: &ProposalStatus) -> bool {
    matches!(status, ProposalStatus::Conflict { .. })
}

/// True while the manager holds this proposal before merging it into the integration commit (drives
/// the amber queued badge).
pub fn proposal_merge_awaits_integration(status: &ProposalStatus) -> bool {
    matches!(
        status,
        ProposalStatus::Queued
            | ProposalStatus::Integrating
            | ProposalStatus::AwaitingConflictRepair { .. }
            | ProposalStatus::AwaitingRepairApproval { .. }
    )
}

/// True once merged into the integration commit while waiting for the batch gate to publish to
/// canonical (still unfinished until landed).
pub fn proposal_merge_is_integrated(status: &ProposalStatus) -> bool {
    matches!(status, ProposalStatus::Integrated { .. })
}

/// Only `Queued` proposals can be withdrawn before entering the merge area; re-approving the same
/// revision reopens the withdrawn record.
pub fn proposal_merge_is_withdrawable(status: &ProposalStatus) -> bool {
    matches!(status, ProposalStatus::Queued)
}

/// The exact queued proposal this chat can still take back, if the manager
/// still holds one. A later Integrated or Landed record beside it does not
/// hide this one: the queued entry is the one Cancel merge names.
pub fn withdrawable_queued_proposal_id<'a>(
    snapshot: &'a ManagerSnapshot,
    identity: &str,
) -> Option<&'a str> {
    snapshot.proposals.iter().find_map(|proposal| {
        (proposal_merge_is_withdrawable(&proposal.status)
            && chat_identity_in_proposal(&proposal.chat_id) == Some(identity))
        .then_some(proposal.proposal_id.as_str())
    })
}

pub fn chat_has_withdrawable_queued_proposal(snapshot: &ManagerSnapshot, identity: &str) -> bool {
    withdrawable_queued_proposal_id(snapshot, identity).is_some()
}

pub fn chat_has_proposal(
    snapshot: &ManagerSnapshot,
    identity: &str,
    matching: impl Fn(&ProposalStatus) -> bool,
) -> bool {
    snapshot.proposals.iter().any(|proposal| {
        matching(&proposal.status) && chat_identity_in_proposal(&proposal.chat_id) == Some(identity)
    })
}

/// Live authority for the sidebar's in-flight lifecycle across windows and restarts; terminal
/// status clears it without a second durable marker to reconcile.
pub fn chat_has_queued_merge(snapshot: &ManagerSnapshot, identity: &str) -> bool {
    chat_has_proposal(snapshot, identity, proposal_merge_still_pending)
}

/// Whether this chat currently owns resolution of one proposal merge which
/// the manager has already abandoned in its own scratch checkout.
pub fn chat_has_conflict(snapshot: &ManagerSnapshot, identity: &str) -> bool {
    chat_has_proposal(snapshot, identity, proposal_merge_is_conflicted)
}

/// Per-stage flags for a chat's proposals; separate bools are required because one chat can have
/// proposals in multiple stages simultaneously before `ChatMergeIndicator` picks one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChatProposalStages {
    pub conflicted: bool,
    pub awaiting_integration: bool,
    pub integrated: bool,
    /// Bridges the interval where the event stream publishes landing before the frontend fetches
    /// the persisted landing-marker snapshot, preventing the row from losing its lifecycle.
    pub landed: bool,
}

impl ChatProposalStages {
    pub fn of(snapshot: &ManagerSnapshot, identity: &str) -> Self {
        let mut stages = Self::default();
        for proposal in &snapshot.proposals {
            if chat_identity_in_proposal(&proposal.chat_id) == Some(identity) {
                stages.include(&proposal.status);
            }
        }
        stages
    }

    fn include(&mut self, status: &ProposalStatus) {
        self.conflicted |= proposal_merge_is_conflicted(status);
        self.awaiting_integration |= proposal_merge_awaits_integration(status);
        self.integrated |= proposal_merge_is_integrated(status);
        self.landed |= matches!(status, ProposalStatus::Landed { .. });
    }
}

/// Batch-computes [`ChatProposalStages`] in one snapshot pass; calling `of` per chat with ~1,600
/// chats and ~24 retained landed proposals walked them every turn and frame.
pub fn proposal_stages_by_chat(snapshot: &ManagerSnapshot) -> BTreeMap<&str, ChatProposalStages> {
    let mut stages = BTreeMap::<&str, ChatProposalStages>::new();
    for proposal in &snapshot.proposals {
        if let Some(identity) = chat_identity_in_proposal(&proposal.chat_id) {
            stages
                .entry(identity)
                .or_default()
                .include(&proposal.status);
        }
    }
    stages
}

/// True while the proposal is in manager hands (queued through landed, including conflict and
/// legacy repair); excludes awaiting-approval, withdrawn, and blocked proposals.
pub fn proposal_merge_was_accepted(status: &ProposalStatus) -> bool {
    proposal_merge_still_pending(status) || matches!(status, ProposalStatus::Landed { .. })
}

/// Distinguishes a chat at its accepted revision (left alone by automatic protocol updates) from
/// one with newer commits; an empty `revision_oid` never matches.
pub fn chat_revision_was_accepted(
    snapshot: &ManagerSnapshot,
    identity: &str,
    revision_oid: &str,
    app_heads: &[(String, String)],
) -> bool {
    !revision_oid.is_empty()
        && snapshot.proposals.iter().any(|proposal| {
            proposal.commit_oid == revision_oid
                && proposal_names_app_heads(proposal, app_heads)
                && proposal_merge_was_accepted(&proposal.status)
                && chat_identity_in_proposal(&proposal.chat_id) == Some(identity)
        })
}

/// Whether `proposal` names exactly the commits of the chat's asset repository
/// worktrees: the rest of the revision, beside SeedDesk's commit. A chat that
/// committed again in an asset repository holds a revision no proposal names.
pub fn proposal_names_app_heads(proposal: &ProposalRecord, app_heads: &[(String, String)]) -> bool {
    proposal.repositories.len() == app_heads.len()
        && app_heads.iter().all(|(repository, head)| {
            proposal
                .repositories
                .iter()
                .any(|part| &part.name == repository && &part.commit_oid == head)
        })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RevisionAtManager {
    /// No accepted record names this exact revision. An earlier part of the
    /// chat's work may still be with the manager or have landed.
    Absent,
    Held,
    Landed {
        canonical_oid: String,
    },
}

/// Looks up exact `(revision_oid, app_heads)` status (newer commits do not match earlier records);
/// `Landed` outranks pending records, and empty `revision_oid` never matches.
pub fn chat_revision_at_manager(
    snapshot: &ManagerSnapshot,
    identity: &str,
    revision_oid: &str,
    app_heads: &[(String, String)],
) -> RevisionAtManager {
    let mut stage = RevisionAtManager::Absent;
    if revision_oid.is_empty() {
        return stage;
    }
    for proposal in &snapshot.proposals {
        if proposal.commit_oid != revision_oid
            || chat_identity_in_proposal(&proposal.chat_id) != Some(identity)
            || !proposal_names_app_heads(proposal, app_heads)
        {
            continue;
        }
        match &proposal.status {
            ProposalStatus::Landed { canonical_oid } => {
                return RevisionAtManager::Landed {
                    canonical_oid: canonical_oid.clone(),
                };
            }
            status if proposal_merge_still_pending(status) => stage = RevisionAtManager::Held,
            _ => {}
        }
    }
    stage
}

/// Whether the manager's records show that the chat's landing `canonical_oid`
/// carried a revision other than `revision_oid`: an earlier part of the chat's
/// work, which says nothing about the commit the chat stands on now.
pub fn chat_landing_carried_other_revision(
    snapshot: &ManagerSnapshot,
    identity: &str,
    canonical_oid: &str,
    revision_oid: &str,
    app_heads: &[(String, String)],
) -> bool {
    snapshot.proposals.iter().any(|proposal| {
        matches!(&proposal.status, ProposalStatus::Landed { canonical_oid: landed } if landed == canonical_oid)
            && chat_identity_in_proposal(&proposal.chat_id) == Some(identity)
            && (proposal.commit_oid != revision_oid
                || !proposal_names_app_heads(proposal, app_heads))
    })
}

/// True if the manager reports any record for this exact revision (any status), superseding
/// window-local request memory; an empty `revision_oid` never matches.
pub fn chat_revision_is_reported(
    snapshot: &ManagerSnapshot,
    identity: &str,
    revision_oid: &str,
) -> bool {
    !revision_oid.is_empty()
        && snapshot.proposals.iter().any(|proposal| {
            proposal.commit_oid == revision_oid
                && chat_identity_in_proposal(&proposal.chat_id) == Some(identity)
        })
}

/// Controls workspace retention: proposals release it on acceptance/terminal states, but a repair
/// chat stays retained through awaiting result/decision and gate verification because a gate
/// failure routes the next repair to that chat.
pub fn chat_has_pending_manager_work(snapshot: &ManagerSnapshot, identity: &str) -> bool {
    let carried =
        |binding: &RepairChatBinding| chat_identity_in_proposal(&binding.chat_id) == Some(identity);
    chat_has_queued_merge(snapshot, identity)
        || matches!(
            &snapshot.phase,
            ManagerPhase::RepairingInChat {
                repair_chat: Some(binding),
                ..
            } if carried(binding)
        )
        || snapshot.repairs.iter().any(|repair| {
            (matches!(
                repair.status,
                RepairStatus::AwaitingEdits
                    | RepairStatus::AwaitingDecision
                    | RepairStatus::AwaitingApproval
            ) || repair.awaits_its_gate(&snapshot.integration))
                && repair.repair_chat.as_ref().is_some_and(carried)
        })
}

/// True when a repair carried by this chat awaits approval or an unexpected-changes decision in the
/// Merge Manager; the Mutator cannot advance either state itself.
pub fn chat_repair_awaits_person(snapshot: &ManagerSnapshot, identity: &str) -> bool {
    snapshot.repairs.iter().any(|repair| {
        matches!(
            repair.status,
            RepairStatus::AwaitingApproval | RepairStatus::AwaitingDecision
        ) && repair
            .repair_chat
            .as_ref()
            .is_some_and(|binding| chat_identity_in_proposal(&binding.chat_id) == Some(identity))
    })
}

pub fn count_remaining_merges(proposals: &[ProposalRecord]) -> usize {
    proposals
        .iter()
        .filter(|proposal| proposal_merge_still_pending(&proposal.status))
        .count()
}

pub fn remaining_merges_label(remaining: usize) -> String {
    format!("{} left", remaining_merges_count(remaining))
}

/// The same count without "left", for a Merge Manager button too narrow to
/// hold the whole of it: "no merges", "1 merge", "3 merges".
pub fn remaining_merges_count(remaining: usize) -> String {
    match remaining {
        0 => "no merges".to_owned(),
        1 => "1 merge".to_owned(),
        n => format!("{n} merges"),
    }
}

pub fn repair_decision_path_count(broker_paths: &[String], acceptance_paths: &[String]) -> String {
    match (broker_paths.len(), acceptance_paths.len()) {
        (0, 0) => panel_text("p1526").to_owned(),
        (0, 1) => panel_text("p1527").to_owned(),
        (0, count) => panel_format("p1528", &[("count", &format!("{}", count))]),
        (1, 0) => panel_text("p1529").to_owned(),
        (count, 0) => panel_format("p1530", &[("count", &format!("{}", count))]),
        (broker, acceptance) => panel_format(
            "p1531",
            &[
                ("broker", &format!("{}", broker)),
                ("acceptance", &format!("{}", acceptance)),
            ],
        ),
    }
}
