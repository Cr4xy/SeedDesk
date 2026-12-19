use super::*;

pub(super) fn submit_proposal(
    shared: &Shared,
    submission: ProposalSubmission<'_>,
) -> Result<ActionResult> {
    let ProposalSubmission {
        automatic,
        chat_id,
        backend,
        model,
        title,
        worktree,
        base_oid,
        commit_oid,
        hot_reloadable,
        documentation_only,
        repositories,
    } = submission;
    if model.recorded_backend() != Some(backend) {
        bail!(
            "proposal model {} does not belong to submitted backend {:?}",
            model.label(),
            backend
        );
    }
    validate_label(chat_id, "chat id")?;
    validate_label(title, "proposal title")?;
    if !worktree.is_absolute() {
        bail!("proposal worktree must be absolute");
    }
    let base_oid = normalize_commit_oid(&shared.paths.repository_root, base_oid)?;
    let commit_oid = normalize_commit_oid(&shared.paths.repository_root, commit_oid)?;
    if automatic {
        require_automatic_proposal_root_safe(shared, &base_oid, &commit_oid)?;
    }
    let repeated = RepeatedSubmission {
        chat_id,
        backend,
        model,
        base_oid: &base_oid,
        commit_oid: &commit_oid,
        hot_reloadable,
        documentation_only,
        repositories,
    };
    {
        let _git_guard = shared
            .git_operation
            .lock()
            .map_err(|_| anyhow!("merge-manager Git lock was poisoned"))?;
        let answered = {
            let mut state = shared.lock_state()?;
            answer_repeated_submission(shared, &mut state, &repeated)?
        };
        if let Some((result, reopened)) = answered {
            drop(_git_guard);
            if reopened {
                shared.changed.notify_all();
            }
            return Ok(result);
        }
    }
    let worktree = canonical_existing(worktree)?;
    let tree = open_chat_worktree(&shared.paths.git_common_directory, &worktree)?;
    if !is_ancestor(&shared.paths.repository_root, &base_oid, &commit_oid)? {
        bail!("proposal base {base_oid} is not an ancestor of {commit_oid}");
    }
    let worktree_head = agent_head(&tree)?;
    if worktree_head != commit_oid {
        bail!("proposal worktree HEAD is {worktree_head}, not submitted commit {commit_oid}");
    }
    require_agent_worktree_clean(&tree, "submitted Mutator worktree")?;
    // Never trust the client's eligibility flag: classify the exact SeedDesk and per-repository
    // ranges directly and require the submitted claim to agree, so stable-boundary changes cannot
    // be downgraded.
    let seeddesk_range = match classify_chat_range(
        &shared.paths.repository_root,
        &base_oid,
        &commit_oid,
        "submitted proposal",
    )? {
        Eligibility::Eligible(range) => range,
        Eligibility::Ineligible(reason) => bail!("{reason}"),
    };
    let checked_repositories = match check_proposal_repositories(shared, repositories)? {
        Eligibility::Eligible(checked) => checked,
        Eligibility::Ineligible(reason) => bail!("{reason}"),
    };
    let range_class = combined_range_class(seeddesk_range, &checked_repositories.changed_paths);
    ensure!(
        !(hot_reloadable && documentation_only),
        "a proposal cannot be both previewable and Markdown-only"
    );
    match &range_class {
        RangeClass::StableBoundary { stable_paths } if hot_reloadable || documentation_only => bail!(
            "submitted proposal eligibility does not match the manager's stable/broker-owned path classification: {}",
            stable_paths.join(", ")
        ),
        RangeClass::GenerationOnly if !hot_reloadable || documentation_only => bail!(
            "submitted proposal eligibility does not match the manager's generation-only classification"
        ),
        RangeClass::DocumentationOnly if !documentation_only || hot_reloadable => bail!(
            "submitted proposal eligibility does not match the manager's Markdown-only classification"
        ),
        _ => {}
    }
    let proposal_id = Uuid::new_v4().to_string();
    let status = ProposalStatus::AwaitingApproval;
    let _git_guard = shared
        .git_operation
        .lock()
        .map_err(|_| anyhow!("merge-manager Git lock was poisoned"))?;
    {
        let mut state = shared.lock_state()?;
        // Recheck while holding the mutation lock in case two retrying clients
        // passed the read-only fast path concurrently.
        if let Some((result, reopened)) = answer_repeated_submission(shared, &mut state, &repeated)?
        {
            drop(state);
            drop(_git_guard);
            if reopened {
                shared.changed.notify_all();
            }
            return Ok(result);
        }
        // Root commit before durable record so Git GC cannot prune it if the chat branch
        // disappears.
        ensure_proposal_reference(&shared.paths.repository_root, &commit_oid)?;
        archive_finished_proposals(&shared.paths.archive_path, &mut state.persistent.proposals)?;
        state.persistent.proposals.push(ProposalRecord {
            submitted_automatically: automatic,
            proposal_id: proposal_id.clone(),
            chat_id: chat_id.to_owned(),
            backend,
            model,
            title: title.to_owned(),
            worktree,
            base_oid,
            commit_oid: commit_oid.clone(),
            hot_reloadable,
            documentation_only,
            approved_unreviewed: false,
            submitted_unix_ms: unix_millis(),
            approved_unix_ms: None,
            approval_candidate_id: None,
            approval_activation_token: None,
            person_approved_range: None,
            status,
            repositories: checked_repositories.repositories,
        });
        shared.record_event_locked(
            &mut state,
            ManagerEventKind::ProposalSubmitted {
                proposal_id: proposal_id.clone(),
                commit_oid: commit_oid.clone(),
            },
        )?;
        // Defer queue-wide retention cleanup to periodic reconciliation so submission latency stays
        // O(1) and does not time out after commit.
    }
    shared.changed.notify_all();
    Ok((
        Some(proposal_id),
        None,
        if documentation_only {
            "Markdown-only proposal recorded and awaiting explicit merge approval".to_owned()
        } else if hot_reloadable {
            "proposal recorded and awaiting explicit approval".to_owned()
        } else {
            "stable-boundary proposal recorded and awaiting explicit approval to merge it untested"
                .to_owned()
        },
    ))
}

/// Stops the active validation run only if it matches expected_oid and expected_attempt, preventing
/// a stale UI press from cancelling a newer run; any queued proposals merge first before
/// restarting.
pub(super) fn cancel_validation(
    shared: &Shared,
    expected_oid: &str,
    expected_attempt: u32,
) -> Result<ActionResult> {
    validate_commit_oid_syntax(expected_oid)?;
    let queued = {
        let mut state = shared.lock_state()?;
        let ManagerPhase::Validating { oid, attempt, .. } = &state.persistent.phase else {
            bail!("the merge manager is not building and testing anything right now");
        };
        if oid != expected_oid || *attempt != expected_attempt {
            bail!(
                "the merge manager is building and testing {oid} attempt {attempt}, not {expected_oid} attempt {expected_attempt}"
            );
        }
        let run = ValidationRun {
            oid: oid.clone(),
            attempt: *attempt,
        };
        let queued = state
            .persistent
            .proposals
            .iter()
            .filter(|proposal| proposal.status == ProposalStatus::Queued)
            .count();
        state.cancel_validation = Some(run);
        queued
    };
    // The supervising thread waits on its child and on this signal; observers
    // of the manager wait on the condition.
    shared.supervision.notify();
    shared.changed.notify_all();
    Ok((
        None,
        None,
        if queued == 0 {
            "stopping the running build and test so it starts over".to_owned()
        } else {
            "stopping the running build and test so queued proposals merge first".to_owned()
        },
    ))
}

/// Normalized submission fields matching the exact form stored in durable proposal records.
pub(super) struct RepeatedSubmission<'a> {
    pub(super) chat_id: &'a str,
    pub(super) backend: RecordedRepairBackend,
    pub(super) model: RepairModel,
    pub(super) base_oid: &'a str,
    pub(super) commit_oid: &'a str,
    pub(super) hot_reloadable: bool,
    pub(super) documentation_only: bool,
    pub(super) repositories: &'a [ProposalRepository],
}

/// Returns any existing durable proposal for the commit (plus whether state changed for observers):
/// Cancelled reopens the same record ID while dropping prior approval evidence, whereas Blocked,
/// Integrating, Integrated, and Landed stay refused.
pub(super) fn answer_repeated_submission(
    shared: &Shared,
    state: &mut RuntimeState,
    repeated: &RepeatedSubmission<'_>,
) -> Result<Option<(ActionResult, bool)>> {
    let Some(index) = state.persistent.proposals.iter().position(|proposal| {
        proposal.chat_id == repeated.chat_id
            && proposal.commit_oid == repeated.commit_oid
            && same_repository_commits(&proposal.repositories, repeated.repositories)
    }) else {
        return Ok(None);
    };
    let existing = &state.persistent.proposals[index];
    require_matching_proposal_retry(
        existing,
        repeated.backend,
        repeated.model,
        repeated.base_oid,
        repeated.hot_reloadable,
        repeated.documentation_only,
        repeated.repositories,
    )?;
    if let ProposalStatus::Blocked { reason } = &existing.status {
        bail!("the Merge Manager stopped this merge and will not queue it again: {reason}");
    }
    let proposal_id = existing.proposal_id.clone();
    let reopening = existing.status == ProposalStatus::Withdrawn;
    // Re-root commit before reopening because Withdrawn drops its retention reference.
    ensure_proposal_reference(&shared.paths.repository_root, repeated.commit_oid)?;
    if !reopening {
        return Ok(Some((
            (
                Some(proposal_id),
                None,
                "exact chat commit was already recorded; returning its durable proposal".to_owned(),
            ),
            false,
        )));
    }
    let proposal = &mut state.persistent.proposals[index];
    proposal.status = ProposalStatus::AwaitingApproval;
    proposal.approved_unix_ms = None;
    proposal.person_approved_range = None;
    proposal.approved_unreviewed = false;
    proposal.approval_candidate_id = None;
    proposal.approval_activation_token = None;
    let status = proposal.status.clone();
    shared.record_event_locked(
        state,
        ManagerEventKind::ProposalStatusChanged {
            proposal_id: proposal_id.clone(),
            status,
        },
    )?;
    Ok(Some((
        (
            Some(proposal_id),
            None,
            "the cancelled merge for this exact chat commit is offered again and awaits approval"
                .to_owned(),
        ),
        true,
    )))
}

pub(super) fn same_repository_commits(
    recorded: &[ProposalRepository],
    submitted: &[ProposalRepository],
) -> bool {
    recorded.len() == submitted.len()
        && submitted.iter().all(|part| {
            recorded.iter().any(|existing| {
                existing.name == part.name && existing.commit_oid == part.commit_oid
            })
        })
}

pub(super) fn require_matching_proposal_retry(
    existing: &ProposalRecord,
    backend: RecordedRepairBackend,
    model: RepairModel,
    base_oid: &str,
    hot_reloadable: bool,
    documentation_only: bool,
    repositories: &[ProposalRepository],
) -> Result<()> {
    let same_repository_bases = repositories.iter().all(|part| {
        existing
            .repositories
            .iter()
            .any(|recorded| recorded.name == part.name && recorded.base_oid == part.base_oid)
    });
    if existing.backend != backend
        || existing.model != model
        || existing.base_oid != base_oid
        || existing.hot_reloadable != hot_reloadable
        || existing.documentation_only != documentation_only
        || !same_repository_commits(&existing.repositories, repositories)
        || !same_repository_bases
    {
        bail!(
            "chat {} commit {} already belongs to a durable proposal with different base, model, backend, or eligibility evidence",
            existing.chat_id,
            existing.commit_oid
        );
    }
    Ok(())
}

/// Who approved a proposal. Only the person's own press covers root code
/// when the batch lands; an automatic approval asked the root-code stop when
/// it was given, and landing asks the stop again for what it brought.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Approver {
    Person,
    Automatic,
}

fn record_approver(proposal: &mut ProposalRecord, approver: Approver) {
    proposal.person_approved_range = (approver == Approver::Person).then(|| ApprovedRange {
        base_oid: proposal.base_oid.clone(),
        commit_oid: proposal.commit_oid.clone(),
    });
}

pub(super) fn approve_proposal(
    shared: &Shared,
    proposal_id: &str,
    expected_commit_oid: &str,
    expected_candidate_id: &str,
    activation_token: &str,
) -> Result<ActionResult> {
    approve_previewed_proposal_as(
        shared,
        proposal_id,
        expected_commit_oid,
        expected_candidate_id,
        activation_token,
        Approver::Person,
    )
}

fn approve_previewed_proposal_as(
    shared: &Shared,
    proposal_id: &str,
    expected_commit_oid: &str,
    expected_candidate_id: &str,
    activation_token: &str,
    approver: Approver,
) -> Result<ActionResult> {
    approve_proposal_with_confirmation_and_hook(
        shared,
        proposal_id,
        expected_commit_oid,
        expected_candidate_id,
        activation_token,
        approver,
        |candidate_id, activation_token, builds| {
            confirm_active_preview(shared, candidate_id, activation_token, builds)
        },
        || Ok(()),
    )
}

/// Lists all valid preview build IDs for the proposal: its SeedDesk commit (bundle or multi-repo
/// previews) and each asset repository commit (single-repo app previews), used to verify broker
/// activation.
pub(super) fn proposal_preview_builds(proposal: &ProposalRecord) -> Vec<String> {
    std::iter::once(proposal.commit_oid.clone())
        .chain(
            proposal
                .repositories
                .iter()
                .map(|repository| repository.commit_oid.clone()),
        )
        .collect()
}

#[cfg(test)]
pub(super) fn approve_proposal_with_confirmation<F>(
    shared: &Shared,
    proposal_id: &str,
    expected_commit_oid: &str,
    expected_candidate_id: &str,
    activation_token: &str,
    confirm_active: F,
) -> Result<ActionResult>
where
    F: FnOnce(&str, &str, &[String]) -> Result<()>,
{
    approve_proposal_with_confirmation_and_hook(
        shared,
        proposal_id,
        expected_commit_oid,
        expected_candidate_id,
        activation_token,
        Approver::Person,
        confirm_active,
        || Ok(()),
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn approve_proposal_with_confirmation_and_hook<F, H>(
    shared: &Shared,
    proposal_id: &str,
    expected_commit_oid: &str,
    expected_candidate_id: &str,
    activation_token: &str,
    approver: Approver,
    confirm_active: F,
    after_status_mutated: H,
) -> Result<ActionResult>
where
    F: FnOnce(&str, &str, &[String]) -> Result<()>,
    H: FnOnce() -> Result<()>,
{
    validate_commit_oid_syntax(expected_commit_oid)?;
    validate_content_id(expected_candidate_id)?;
    validate_activation_token(activation_token)?;
    let preview_builds = {
        let state = shared.lock_state()?;
        let proposal = state
            .persistent
            .proposals
            .iter()
            .find(|proposal| proposal.proposal_id == proposal_id)
            .ok_or_else(|| anyhow!("unknown proposal {proposal_id}"))?;
        validate_proposal_approval_identity(
            proposal,
            expected_commit_oid,
            expected_candidate_id,
            activation_token,
        )?;
        if proposal.approval_candidate_id.is_some() {
            return Ok((
                Some(proposal_id.to_owned()),
                None,
                "exact proposal approval was already durably accepted".to_owned(),
            ));
        }
        require_proposal_approval_compatible_phase(&state.persistent.phase)?;
        if proposal.documentation_only {
            bail!(
                "Markdown-only proposal has no preview evidence; approve it through the documentation approval action"
            );
        }
        if !proposal.hot_reloadable {
            bail!(
                "stable-boundary proposal has no preview evidence; approve it through the stable-boundary approval action"
            );
        }
        require_awaiting_approval(&proposal.status)?;
        proposal_preview_builds(proposal)
    };

    // Submission and the UI's early preview check are deliberately not
    // authoritative. Confirm the exact activation identity synchronously at
    // the manager boundary immediately before accepting it durably.
    let normalized = normalize_commit_oid(&shared.paths.repository_root, expected_commit_oid)?;
    if normalized != expected_commit_oid {
        bail!("approval commit identity was not canonical");
    }
    confirm_active(expected_candidate_id, activation_token, &preview_builds)?;

    {
        let mut state = shared.lock_state()?;
        require_proposal_approval_compatible_phase(&state.persistent.phase)?;
        let proposal = find_proposal_mut(&mut state.persistent.proposals, proposal_id)?;
        validate_proposal_approval_identity(
            proposal,
            expected_commit_oid,
            expected_candidate_id,
            activation_token,
        )?;
        if proposal.approval_candidate_id.is_some() {
            return Ok((
                Some(proposal_id.to_owned()),
                None,
                "exact proposal approval was already durably accepted".to_owned(),
            ));
        }
        if proposal.status != ProposalStatus::AwaitingApproval {
            bail!(
                "proposal changed while its active preview was being confirmed; approval was not accepted"
            );
        }
        proposal.approved_unix_ms = Some(unix_millis());
        record_approver(proposal, approver);
        proposal.approval_candidate_id = Some(expected_candidate_id.to_owned());
        proposal.approval_activation_token = Some(activation_token.to_owned());
        proposal.status = ProposalStatus::Queued;
        let status = proposal.status.clone();
        shared.persist_locked(&state)?;
        after_status_mutated()?;
        shared.record_event_locked(
            &mut state,
            ManagerEventKind::ProposalStatusChanged {
                proposal_id: proposal_id.to_owned(),
                status,
            },
        )?;
    };
    shared.changed.notify_all();
    shared.wake("proposal approved")?;
    Ok((
        Some(proposal_id.to_owned()),
        None,
        "proposal queued for integration".to_owned(),
    ))
}

/// Approves a stable-boundary proposal without preview evidence (none is publishable), binding to
/// the exact commit; the manager's integration gate remains authoritative and landing requires a
/// whole-session restart.
pub(super) fn approve_stable_proposal(
    shared: &Shared,
    proposal_id: &str,
    expected_commit_oid: &str,
) -> Result<ActionResult> {
    approve_stable_proposal_as(shared, proposal_id, expected_commit_oid, Approver::Person)
}

fn approve_stable_proposal_as(
    shared: &Shared,
    proposal_id: &str,
    expected_commit_oid: &str,
    approver: Approver,
) -> Result<ActionResult> {
    validate_commit_oid_syntax(expected_commit_oid)?;
    {
        let state = shared.lock_state()?;
        let proposal = state
            .persistent
            .proposals
            .iter()
            .find(|proposal| proposal.proposal_id == proposal_id)
            .ok_or_else(|| anyhow!("unknown proposal {proposal_id}"))?;
        validate_stable_proposal_approval_identity(proposal, expected_commit_oid)?;
        if proposal.approved_unix_ms.is_some() {
            return Ok((
                Some(proposal_id.to_owned()),
                None,
                "exact proposal approval was already durably accepted".to_owned(),
            ));
        }
        require_proposal_approval_compatible_phase(&state.persistent.phase)?;
        require_awaiting_approval(&proposal.status)?;
    }

    let normalized = normalize_commit_oid(&shared.paths.repository_root, expected_commit_oid)?;
    if normalized != expected_commit_oid {
        bail!("approval commit identity was not canonical");
    }

    {
        let mut state = shared.lock_state()?;
        require_proposal_approval_compatible_phase(&state.persistent.phase)?;
        let proposal = find_proposal_mut(&mut state.persistent.proposals, proposal_id)?;
        validate_stable_proposal_approval_identity(proposal, expected_commit_oid)?;
        if proposal.approved_unix_ms.is_some() {
            return Ok((
                Some(proposal_id.to_owned()),
                None,
                "exact proposal approval was already durably accepted".to_owned(),
            ));
        }
        if proposal.status != ProposalStatus::AwaitingApproval {
            bail!(
                "proposal changed while its approval was being recorded; approval was not accepted"
            );
        }
        proposal.approved_unix_ms = Some(unix_millis());
        record_approver(proposal, approver);
        proposal.status = ProposalStatus::Queued;
        let status = proposal.status.clone();
        shared.persist_locked(&state)?;
        shared.record_event_locked(
            &mut state,
            ManagerEventKind::ProposalStatusChanged {
                proposal_id: proposal_id.to_owned(),
                status,
            },
        )?;
    };
    shared.changed.notify_all();
    shared.wake("stable proposal approved")?;
    Ok((
        Some(proposal_id.to_owned()),
        None,
        "stable-boundary proposal queued for integration; use Restart SeedDesk after it lands"
            .to_owned(),
    ))
}

/// Approves a previewable proposal when a desktop handshake mismatch prevents preview activation;
/// binds to the exact commit, records missing preview evidence for audit, and keeps the integration
/// gate authoritative.
pub(super) fn approve_unreviewed_proposal(
    shared: &Shared,
    proposal_id: &str,
    expected_commit_oid: &str,
) -> Result<ActionResult> {
    approve_unreviewed_proposal_as(shared, proposal_id, expected_commit_oid, Approver::Person)
}

fn approve_unreviewed_proposal_as(
    shared: &Shared,
    proposal_id: &str,
    expected_commit_oid: &str,
    approver: Approver,
) -> Result<ActionResult> {
    validate_commit_oid_syntax(expected_commit_oid)?;
    {
        let state = shared.lock_state()?;
        let proposal = state
            .persistent
            .proposals
            .iter()
            .find(|proposal| proposal.proposal_id == proposal_id)
            .ok_or_else(|| anyhow!("unknown proposal {proposal_id}"))?;
        validate_unreviewed_proposal_approval_identity(proposal, expected_commit_oid)?;
        if proposal.approved_unix_ms.is_some() {
            return Ok((
                Some(proposal_id.to_owned()),
                None,
                "exact proposal approval was already durably accepted".to_owned(),
            ));
        }
        require_proposal_approval_compatible_phase(&state.persistent.phase)?;
        require_awaiting_approval(&proposal.status)?;
    }

    let normalized = normalize_commit_oid(&shared.paths.repository_root, expected_commit_oid)?;
    if normalized != expected_commit_oid {
        bail!("approval commit identity was not canonical");
    }

    {
        let mut state = shared.lock_state()?;
        require_proposal_approval_compatible_phase(&state.persistent.phase)?;
        let proposal = find_proposal_mut(&mut state.persistent.proposals, proposal_id)?;
        validate_unreviewed_proposal_approval_identity(proposal, expected_commit_oid)?;
        if proposal.approved_unix_ms.is_some() {
            return Ok((
                Some(proposal_id.to_owned()),
                None,
                "exact proposal approval was already durably accepted".to_owned(),
            ));
        }
        if proposal.status != ProposalStatus::AwaitingApproval {
            bail!(
                "proposal changed while its approval was being recorded; approval was not accepted"
            );
        }
        proposal.approved_unix_ms = Some(unix_millis());
        record_approver(proposal, approver);
        proposal.approved_unreviewed = true;
        proposal.status = ProposalStatus::Queued;
        let status = proposal.status.clone();
        shared.persist_locked(&state)?;
        shared.record_event_locked(
            &mut state,
            ManagerEventKind::ProposalStatusChanged {
                proposal_id: proposal_id.to_owned(),
                status,
            },
        )?;
    };
    shared.changed.notify_all();
    shared.wake("untested proposal approved")?;
    Ok((
        Some(proposal_id.to_owned()),
        None,
        "proposal queued for integration without a preview; nobody saw this candidate run"
            .to_owned(),
    ))
}

/// Approve an exact Markdown-only proposal without preview or gate evidence.
/// The manager repeats the path classification itself; the Mutator's claim is
/// never enough to turn this action into code-change authority.
pub(super) fn approve_documentation_proposal(
    shared: &Shared,
    proposal_id: &str,
    expected_commit_oid: &str,
) -> Result<ActionResult> {
    approve_documentation_proposal_as(shared, proposal_id, expected_commit_oid, Approver::Person)
}

fn approve_documentation_proposal_as(
    shared: &Shared,
    proposal_id: &str,
    expected_commit_oid: &str,
    approver: Approver,
) -> Result<ActionResult> {
    validate_commit_oid_syntax(expected_commit_oid)?;
    let proposal = {
        let state = shared.lock_state()?;
        let proposal = state
            .persistent
            .proposals
            .iter()
            .find(|proposal| proposal.proposal_id == proposal_id)
            .ok_or_else(|| anyhow!("unknown proposal {proposal_id}"))?;
        validate_documentation_proposal_approval_identity(proposal, expected_commit_oid)?;
        if proposal.approved_unix_ms.is_some() {
            return Ok((
                Some(proposal_id.to_owned()),
                None,
                "exact documentation approval was already durably accepted".to_owned(),
            ));
        }
        require_proposal_approval_compatible_phase(&state.persistent.phase)?;
        require_awaiting_approval(&proposal.status)?;
        proposal.clone()
    };

    let normalized = normalize_commit_oid(&shared.paths.repository_root, expected_commit_oid)?;
    ensure!(
        normalized == expected_commit_oid,
        "approval commit identity was not canonical"
    );
    let seeddesk_range = match classify_chat_range(
        &shared.paths.repository_root,
        &proposal.base_oid,
        &proposal.commit_oid,
        "documentation proposal approval",
    )? {
        Eligibility::Eligible(range) => range,
        Eligibility::Ineligible(reason) => bail!("{reason}"),
    };
    let repository_paths = match proposal_repository_paths(shared, &proposal)? {
        Eligibility::Eligible(paths) => paths,
        Eligibility::Ineligible(reason) => bail!("{reason}"),
    };
    if combined_range_class(seeddesk_range, &repository_paths) != RangeClass::DocumentationOnly {
        bail!("documentation approval is valid only for an exact Markdown-only range");
    }

    {
        let mut state = shared.lock_state()?;
        require_proposal_approval_compatible_phase(&state.persistent.phase)?;
        let proposal = find_proposal_mut(&mut state.persistent.proposals, proposal_id)?;
        validate_documentation_proposal_approval_identity(proposal, expected_commit_oid)?;
        if proposal.approved_unix_ms.is_some() {
            return Ok((
                Some(proposal_id.to_owned()),
                None,
                "exact documentation approval was already durably accepted".to_owned(),
            ));
        }
        ensure!(
            proposal.status == ProposalStatus::AwaitingApproval,
            "proposal changed while its approval was being recorded; approval was not accepted"
        );
        proposal.approved_unix_ms = Some(unix_millis());
        record_approver(proposal, approver);
        proposal.status = ProposalStatus::Queued;
        let status = proposal.status.clone();
        shared.persist_locked(&state)?;
        shared.record_event_locked(
            &mut state,
            ManagerEventKind::ProposalStatusChanged {
                proposal_id: proposal_id.to_owned(),
                status,
            },
        )?;
    }
    shared.changed.notify_all();
    shared.wake("documentation proposal approved")?;
    Ok((
        Some(proposal_id.to_owned()),
        None,
        "Markdown-only proposal queued for integration".to_owned(),
    ))
}

pub(super) fn validate_stable_proposal_approval_identity(
    proposal: &ProposalRecord,
    expected_commit_oid: &str,
) -> Result<()> {
    if proposal.commit_oid != expected_commit_oid {
        bail!(
            "approval names {}, but proposal is exactly {}",
            expected_commit_oid,
            proposal.commit_oid
        );
    }
    if proposal.documentation_only {
        bail!("Markdown-only proposal requires its documentation approval action");
    }
    if proposal.hot_reloadable {
        bail!("generation-only proposal approval requires its exact tested preview");
    }
    if proposal.approval_candidate_id.is_some() || proposal.approval_activation_token.is_some() {
        bail!("stable-boundary proposal unexpectedly carries preview approval evidence");
    }
    Ok(())
}

/// Ensures unreviewed approval applies only to previewable proposals lacking preview evidence;
/// stable-boundary, Markdown-only, and already-previewed proposals must use their own approval
/// actions.
pub(super) fn validate_unreviewed_proposal_approval_identity(
    proposal: &ProposalRecord,
    expected_commit_oid: &str,
) -> Result<()> {
    ensure!(
        proposal.commit_oid == expected_commit_oid,
        "approval names {}, but proposal is exactly {}",
        expected_commit_oid,
        proposal.commit_oid
    );
    ensure!(
        !proposal.documentation_only,
        "Markdown-only proposal requires its documentation approval action"
    );
    ensure!(
        proposal.hot_reloadable,
        "stable-boundary proposal requires its own stable-boundary approval action"
    );
    ensure!(
        proposal.approval_candidate_id.is_none() && proposal.approval_activation_token.is_none(),
        "proposal already carries preview approval evidence"
    );
    Ok(())
}

pub(super) fn validate_documentation_proposal_approval_identity(
    proposal: &ProposalRecord,
    expected_commit_oid: &str,
) -> Result<()> {
    ensure!(
        proposal.commit_oid == expected_commit_oid,
        "approval names {}, but proposal is exactly {}",
        expected_commit_oid,
        proposal.commit_oid
    );
    ensure!(
        proposal.documentation_only && !proposal.hot_reloadable,
        "proposal is not recorded as Markdown-only"
    );
    ensure!(
        proposal.approval_candidate_id.is_none() && proposal.approval_activation_token.is_none(),
        "Markdown-only proposal unexpectedly carries preview approval evidence"
    );
    Ok(())
}

/// Refuses approval for non-awaiting proposals with state-specific reasons and next steps,
/// preventing distinct states (in-flight, finished, stopped, or withdrawn) from collapsing into one
/// ambiguous error.
pub(super) fn require_awaiting_approval(status: &ProposalStatus) -> Result<()> {
    let refusal = match status {
        ProposalStatus::AwaitingApproval => return Ok(()),
        ProposalStatus::Queued => {
            "this merge is already approved and waiting for the Merge Manager to take it".to_owned()
        }
        ProposalStatus::Integrating => {
            "the Merge Manager is merging this revision right now".to_owned()
        }
        ProposalStatus::Conflict { .. } => {
            "this merge stopped on a conflict, and its own chat has been asked to resolve it"
                .to_owned()
        }
        ProposalStatus::AwaitingConflictRepair { .. }
        | ProposalStatus::AwaitingRepairApproval { .. } => {
            "this merge is waiting on a repair of the conflict it ran into".to_owned()
        }
        ProposalStatus::Integrated { .. } => {
            "this revision is already merged and is waiting to be published into the canonical checkout"
                .to_owned()
        }
        ProposalStatus::Landed { .. } => {
            "this revision has already landed in the canonical checkout".to_owned()
        }
        ProposalStatus::Withdrawn => {
            "this merge was cancelled; submit the same revision again to offer it once more"
                .to_owned()
        }
        ProposalStatus::Blocked { reason } => {
            format!("the Merge Manager stopped this merge: {reason}")
        }
    };
    bail!("{refusal}")
}

pub(super) fn require_proposal_approval_compatible_phase(phase: &ManagerPhase) -> Result<()> {
    if matches!(phase, ManagerPhase::AdoptingCanonical { .. }) {
        bail!("proposal approval is waiting for durable canonical adoption recovery to complete");
    }
    Ok(())
}

pub(super) fn validate_commit_oid_syntax(oid: &str) -> Result<()> {
    if !matches!(oid.len(), 40 | 64)
        || !oid
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        bail!("commit OID must be a complete lowercase hexadecimal object ID");
    }
    Ok(())
}

pub(super) fn validate_proposal_approval_identity(
    proposal: &ProposalRecord,
    expected_commit_oid: &str,
    expected_candidate_id: &str,
    activation_token: &str,
) -> Result<()> {
    if proposal.commit_oid != expected_commit_oid {
        bail!(
            "approval names {}, but proposal is exactly {}",
            expected_commit_oid,
            proposal.commit_oid
        );
    }
    match (
        proposal.approval_candidate_id.as_deref(),
        proposal.approval_activation_token.as_deref(),
    ) {
        (None, None) => Ok(()),
        (Some(candidate_id), Some(token))
            if candidate_id == expected_candidate_id && token == activation_token =>
        {
            Ok(())
        }
        (Some(_), Some(_)) => {
            bail!("approval candidate or activation token does not match durable evidence")
        }
        _ => bail!("proposal contains incomplete durable approval evidence"),
    }
}

/// Withdraws a proposal reversibly: resubmitting the same commit reopens this record in
/// answer_repeated_submission, which decides which terminal or in-flight states remain refused.
pub(super) fn withdraw_proposal(shared: &Shared, proposal_id: &str) -> Result<ActionResult> {
    {
        let mut state = shared.lock_state()?;
        let proposal = find_proposal_mut(&mut state.persistent.proposals, proposal_id)?;
        if !matches!(
            proposal.status,
            ProposalStatus::AwaitingApproval
                | ProposalStatus::Queued
                | ProposalStatus::Blocked { .. }
        ) {
            bail!("proposal can no longer be withdrawn mechanically");
        }
        proposal.status = ProposalStatus::Withdrawn;
        let status = proposal.status.clone();
        shared.record_event_locked(
            &mut state,
            ManagerEventKind::ProposalStatusChanged {
                proposal_id: proposal_id.to_owned(),
                status,
            },
        )?;
    }
    shared.changed.notify_all();
    Ok((
        Some(proposal_id.to_owned()),
        None,
        "proposal withdrawn".to_owned(),
    ))
}

pub(super) fn pause_manager(shared: &Shared, reason: &str) -> Result<ActionResult> {
    pause_manager_with_hook(shared, reason, || Ok(()))
}

pub(super) fn pause_manager_with_hook<F>(
    shared: &Shared,
    reason: &str,
    after_state_persisted: F,
) -> Result<ActionResult>
where
    F: FnOnce() -> Result<()>,
{
    validate_label(reason, "pause reason")?;
    {
        let mut state = shared.lock_state()?;
        state.persistent.pause_requested = Some(reason.to_owned());
        let should_change_phase = !state.persistent.phase.is_transactional()
            && !matches!(
                state.persistent.phase,
                ManagerPhase::RepairingInChat { .. }
                    | ManagerPhase::AwaitingRepairApproval { .. }
                    | ManagerPhase::AwaitingUnexpectedRepairDecision { .. }
            );
        if should_change_phase {
            let _ = shared.set_phase_locked_with_hook(
                &mut state,
                ManagerPhase::Paused {
                    reason: reason.to_owned(),
                },
                after_state_persisted,
            )?;
        } else {
            shared.persist_locked(&state)?;
            after_state_persisted()?;
        }
        shared.record_event_locked(
            &mut state,
            ManagerEventKind::PauseRequested {
                reason: reason.to_owned(),
            },
        )?;
    }
    // Notify outside state mutex so observers snapshot coherently and wake even without a phase
    // transition.
    shared.changed.notify_all();
    Ok((None, None, "pause requested".to_owned()))
}

pub(super) fn resume_manager(shared: &Shared) -> Result<ActionResult> {
    let phase_changed = {
        let mut state = shared.lock_state()?;
        state.persistent.pause_requested = None;
        if matches!(
            state.persistent.phase,
            ManagerPhase::Paused { .. } | ManagerPhase::Blocked { .. }
        ) {
            let pending = state
                .persistent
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
            let phase = match pending.as_slice() {
                [] => ManagerPhase::Idle,
                [repair] => repair_phase(repair, &state.persistent),
                _ => ManagerPhase::Blocked {
                    reason: "multiple durable repair operations are simultaneously pending"
                        .to_owned(),
                    recovery: "inspect the durable repair records and restore one exact operation before resuming; a context-free repair action is unsafe"
                        .to_owned(),
                },
            };
            shared.set_phase_locked(&mut state, phase)?
        } else {
            shared.persist_locked(&state)?;
            false
        }
    };
    if phase_changed {
        shared.changed.notify_all();
    }
    shared.wake("explicit resume action")?;
    Ok((None, None, "manager resumed".to_owned()))
}

pub(super) fn adopt_canonical(
    shared: &Shared,
    expected_branch: &str,
    expected_oid: &str,
) -> Result<ActionResult> {
    adopt_canonical_with_hook(shared, expected_branch, expected_oid, || Ok(()))
}

pub(super) fn adopt_canonical_with_hook<F>(
    shared: &Shared,
    expected_branch: &str,
    expected_oid: &str,
    before_reset: F,
) -> Result<ActionResult>
where
    F: FnOnce() -> Result<()>,
{
    let purpose = CrossProcessLockPurpose::CanonicalBranchAdoption;
    let _canonical_guard = try_lock_canonical_operation(shared, purpose)?.ok_or_else(|| {
        anyhow!(
            "another canonical build or landing is in progress; {}",
            canonical_operation_contention_detail(shared, purpose)
        )
    })?;
    let _git_guard = shared
        .git_operation
        .lock()
        .map_err(|_| anyhow!("merge-manager Git lock was poisoned"))?;
    let observation = inspect_canonical(&shared.paths.repository_root)?;
    let expected_oid = normalize_commit_oid(&shared.paths.repository_root, expected_oid)?;
    if observation.branch != expected_branch || observation.oid != expected_oid {
        bail!(
            "canonical checkout changed: observed {} at {}, expected {} at {}",
            observation.branch,
            observation.oid,
            expected_branch,
            expected_oid
        );
    }
    if !observation.clean {
        bail!(
            "canonical checkout must be clean before adoption: {}",
            observation
                .dirty_detail
                .as_deref()
                .unwrap_or("cleanliness check found an unspecified input")
        );
    }
    // Hold state mutex across scratch/ref reset (canonical -> Git -> state lock order) because
    // approval only locks state.
    let mut state = shared.lock_state()?;
    let intent_already_durable = match &state.persistent.phase {
        ManagerPhase::AdoptingCanonical { branch, oid }
            if branch == expected_branch && oid == &expected_oid =>
        {
            true
        }
        ManagerPhase::Idle | ManagerPhase::Blocked { .. } => false,
        phase => bail!("canonical adoption is unsafe while manager phase is {phase:?}"),
    };
    if canonical_adoption_has_pending_work(&state.persistent) {
        bail!("cannot adopt a rewritten canonical branch while proposals are pending");
    }
    let mut phase_changed = false;
    if !intent_already_durable {
        if !shared.admit_transaction_locked(&mut state)? {
            drop(state);
            shared.changed.notify_all();
            bail!("canonical adoption was not started because the manager is paused");
        }
        // Persist AdoptingCanonical intent before reset or update-ref for crash recovery.
        phase_changed |= shared.set_phase_locked(
            &mut state,
            ManagerPhase::AdoptingCanonical {
                branch: expected_branch.to_owned(),
                oid: expected_oid.clone(),
            },
        )?;
    }
    before_reset()?;
    phase_changed |= complete_canonical_adoption_locked(
        shared,
        &mut state,
        expected_branch,
        &expected_oid,
        unix_millis(),
    )?;
    drop(state);
    if phase_changed {
        shared.changed.notify_all();
    }
    shared.wake("canonical branch explicitly adopted")?;
    Ok((None, None, "canonical branch and commit adopted".to_owned()))
}

pub(super) fn canonical_adoption_has_pending_work(state: &PersistentState) -> bool {
    state.proposals.iter().any(|proposal| {
        matches!(
            proposal.status,
            ProposalStatus::Queued
                | ProposalStatus::Integrating
                | ProposalStatus::Conflict { .. }
                | ProposalStatus::AwaitingConflictRepair { .. }
                | ProposalStatus::AwaitingRepairApproval { .. }
                | ProposalStatus::Integrated { .. }
        )
    }) || state.repairs.iter().any(|repair| {
        matches!(
            repair.status,
            RepairStatus::AwaitingEdits
                | RepairStatus::AwaitingApproval
                | RepairStatus::AwaitingDecision
        )
    }) || state.integration.pending_publication_oid.is_some()
}

pub(super) fn complete_canonical_adoption_locked(
    shared: &Shared,
    state: &mut RuntimeState,
    expected_branch: &str,
    expected_oid: &str,
    observed_unix_ms: u64,
) -> Result<bool> {
    complete_canonical_adoption_locked_with_hook(
        shared,
        state,
        expected_branch,
        expected_oid,
        observed_unix_ms,
        || Ok(()),
    )
}

pub(super) fn complete_canonical_adoption_locked_with_hook<F>(
    shared: &Shared,
    state: &mut RuntimeState,
    expected_branch: &str,
    expected_oid: &str,
    observed_unix_ms: u64,
    after_reset: F,
) -> Result<bool>
where
    F: FnOnce() -> Result<()>,
{
    if !matches!(
        &state.persistent.phase,
        ManagerPhase::AdoptingCanonical { branch, oid }
            if branch == expected_branch && oid == expected_oid
    ) {
        bail!("durable canonical adoption intent changed before completion");
    }
    if canonical_adoption_has_pending_work(&state.persistent) {
        bail!("durable canonical adoption gained pending integration work");
    }
    reset_scratch_to_locked(shared, expected_oid)?;
    after_reset()?;
    state.persistent.canonical.branch = Some(expected_branch.to_owned());
    state.persistent.canonical.observed_oid = Some(expected_oid.to_owned());
    state.persistent.canonical.integration_base_oid = Some(expected_oid.to_owned());
    state.persistent.canonical.clean = true;
    state.persistent.canonical.observed_unix_ms = Some(observed_unix_ms);
    state.persistent.integration.oid = Some(expected_oid.to_owned());
    invalidate_integration_validation(&mut state.persistent);
    reset_validation_failures(&mut state.persistent);
    clear_dependency_approval_locked(shared, state)?;
    shared.set_phase_locked(state, ManagerPhase::Idle)
}

pub(super) fn validate_label(value: &str, name: &str) -> Result<()> {
    if value.is_empty() || value.len() > 512 {
        bail!("{name} must contain between 1 and 512 bytes");
    }
    if value.chars().any(char::is_control) {
        bail!("{name} contains a control character");
    }
    Ok(())
}

pub(super) fn find_proposal_mut<'a>(
    proposals: &'a mut [ProposalRecord],
    proposal_id: &str,
) -> Result<&'a mut ProposalRecord> {
    proposals
        .iter_mut()
        .find(|proposal| proposal.proposal_id == proposal_id)
        .ok_or_else(|| anyhow!("unknown proposal {proposal_id}"))
}

pub(super) fn find_repair<'a>(
    repairs: &'a [RepairRecord],
    operation_id: &str,
) -> Result<&'a RepairRecord> {
    repairs
        .iter()
        .find(|repair| repair.operation_id == operation_id)
        .ok_or_else(|| anyhow!("unknown repair operation {operation_id}"))
}

pub(super) fn find_repair_mut<'a>(
    repairs: &'a mut [RepairRecord],
    operation_id: &str,
) -> Result<&'a mut RepairRecord> {
    repairs
        .iter_mut()
        .find(|repair| repair.operation_id == operation_id)
        .ok_or_else(|| anyhow!("unknown repair operation {operation_id}"))
}

/// Recompute root eligibility from the exact commits and the person's own
/// setting, never a client's flag.
fn require_automatic_proposal_root_safe(shared: &Shared, base: &str, head: &str) -> Result<()> {
    let range = match classify_chat_range(
        &shared.paths.repository_root,
        base,
        head,
        "automatic proposal",
    )? {
        Eligibility::Eligible(range) => range,
        Eligibility::Ineligible(reason) => bail!("{reason}"),
    };
    let root = seeddesk_workflow::preview_closure::root_code_changes_for_range(
        &shared.paths.repository_root,
        base,
        head,
        &range.changed_paths,
    );
    let stops = seeddesk_workflow::preview_closure::root_code_stops_automatic_merges(
        &shared.paths.shared_state_directory,
    );
    if let Some(reason) = root.automatic_merge_refusal(stops) {
        bail!("{reason}");
    }
    Ok(())
}

pub(super) fn approve_automatic_proposal(
    shared: &Shared,
    proposal_id: &str,
    expected_commit_oid: &str,
    expected_candidate_id: Option<&str>,
    activation_token: Option<&str>,
) -> Result<ActionResult> {
    validate_commit_oid_syntax(expected_commit_oid)?;
    let proposal = {
        let state = shared.lock_state()?;
        state
            .persistent
            .proposals
            .iter()
            .find(|proposal| proposal.proposal_id == proposal_id)
            .cloned()
            .ok_or_else(|| anyhow!("unknown proposal {proposal_id}"))?
    };
    ensure!(
        proposal.commit_oid == expected_commit_oid,
        "automatic approval does not name the recorded commit"
    );
    require_automatic_proposal_root_safe(shared, &proposal.base_oid, &proposal.commit_oid)?;
    match (expected_candidate_id, activation_token) {
        (Some(candidate), Some(token)) => {
            return approve_previewed_proposal_as(
                shared,
                proposal_id,
                expected_commit_oid,
                candidate,
                token,
                Approver::Automatic,
            )
        }
        (None, None) => {}
        _ => bail!("automatic preview approval needs both its preview and activation token"),
    }
    if proposal.documentation_only {
        approve_documentation_proposal_as(
            shared,
            proposal_id,
            expected_commit_oid,
            Approver::Automatic,
        )
    } else if proposal.hot_reloadable {
        approve_unreviewed_proposal_as(
            shared,
            proposal_id,
            expected_commit_oid,
            Approver::Automatic,
        )
    } else {
        approve_stable_proposal_as(
            shared,
            proposal_id,
            expected_commit_oid,
            Approver::Automatic,
        )
    }
}
