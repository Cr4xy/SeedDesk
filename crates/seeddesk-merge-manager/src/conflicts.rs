use super::*;

/// Caller holds `git_operation`. Aborts the manager's stopped merge and verifies the scratch
/// checkout matches the clean integration commit before publishing `Conflict`, keeping the queue
/// isolated from any repair's index or worktree.
pub(super) fn delegate_proposal_conflict_locked(
    shared: &Shared,
    operation_id: &str,
    proposal_id: &str,
    integration_oid: &str,
    repositories: Vec<RepositoryCommit>,
) -> Result<()> {
    abort_operation_if_present(
        &shared.paths.scratch_worktree,
        GitOperationKind::MergeProposal,
    )?;
    reset_scratch_to_locked(shared, integration_oid)?;
    let landed = landed_collision(shared, proposal_id);
    let status = ProposalStatus::Conflict {
        operation_id: operation_id.to_owned(),
        integration_oid: integration_oid.to_owned(),
        notice: None,
        repositories,
    };
    {
        let mut state = shared.lock_state()?;
        let proposal = find_proposal_mut(&mut state.persistent.proposals, proposal_id)?;
        if proposal.status != ProposalStatus::Integrating {
            bail!(
                "proposal {proposal_id} changed status before its merge conflict could be delegated"
            );
        }
        proposal.status = status.clone();
        let _ = shared.set_phase_locked(&mut state, ManagerPhase::Idle)?;
        shared.record_event_locked(
            &mut state,
            ManagerEventKind::ProposalStatusChanged {
                proposal_id: proposal_id.to_owned(),
                status,
            },
        )?;
        shared.record_event_locked(
            &mut state,
            ManagerEventKind::Diagnostic {
                message: format!(
                    "Proposal {proposal_id} conflicted and was returned to its originating chat; the integration queue remains available"
                ),
            },
        )?;
        shared.record_event_locked(
            &mut state,
            ManagerEventKind::Diagnostic {
                message: bounded(&landed),
            },
        )?;
    }
    shared.changed.notify_all();
    Ok(())
}

const LANDED_COLLISION_PATHS_NAMED: usize = 8;

/// Diagnostic-only record (never drives decisions): classifies whether a conflict already collides
/// with landed canonical or only with unlanded proposals in the integration batch.
fn landed_collision(shared: &Shared, proposal_id: &str) -> String {
    let measured = (|| -> Result<String> {
        let (commit_oid, canonical_oid) = {
            let state = shared.lock_state()?;
            let proposal = state
                .persistent
                .proposals
                .iter()
                .find(|proposal| proposal.proposal_id == proposal_id)
                .with_context(|| format!("proposal {proposal_id} is not in the queue"))?;
            let canonical = &state.persistent.canonical;
            let canonical_oid = canonical
                .integration_base_oid
                .clone()
                .or_else(|| canonical.observed_oid.clone())
                .context("no canonical commit has been observed")?;
            (proposal.commit_oid.clone(), canonical_oid)
        };
        let output = run_git(
            &shared.paths.scratch_worktree,
            [
                "merge-tree",
                "--write-tree",
                "--no-messages",
                "--name-only",
                &canonical_oid,
                &commit_oid,
            ],
        )?;
        match output.status.code() {
            Some(0) => Ok(format!(
                "Proposal {proposal_id} merges into canonical {canonical_oid} cleanly: it conflicts only with unlanded work the integration carries"
            )),
            Some(1) => {
                // The merged tree first, then one conflicted path per line.
                let paths = output
                    .stdout
                    .lines()
                    .skip(1)
                    .take_while(|line| !line.is_empty())
                    .collect::<Vec<_>>();
                let mut named = paths
                    .iter()
                    .take(LANDED_COLLISION_PATHS_NAMED)
                    .copied()
                    .collect::<Vec<_>>()
                    .join(", ");
                if paths.len() > LANDED_COLLISION_PATHS_NAMED {
                    named.push_str(&format!(
                        " and {} more",
                        paths.len() - LANDED_COLLISION_PATHS_NAMED
                    ));
                }
                Ok(format!(
                    "Proposal {proposal_id} conflicts with canonical {canonical_oid} by itself, in {} {}: {named}",
                    paths.len(),
                    if paths.len() == 1 { "file" } else { "files" }
                ))
            }
            _ => {
                require_git_success(&output, "trial-merge the proposal into canonical")?;
                bail!("Git answered a trial merge with success and no verdict")
            }
        }
    })();
    measured.unwrap_or_else(|error| {
        format!("Proposal {proposal_id} could not be compared with canonical by itself: {error:#}")
    })
}

#[derive(Debug)]
pub(super) enum ChatConflictObservation {
    /// The chat is still carrying this delegation: a Git operation is in
    /// progress, the tree is uncommitted, HEAD is moving under the read, or
    /// nothing has been committed past the accepted proposal yet.
    Pending,
    /// Queue moved past the integration commit this chat was asked to merge; the delegation is
    /// renewed against the current integration rather than ended.
    Superseded {
        head_oid: String,
        integration_oid: String,
        repositories: Vec<RepositoryCommit>,
        reason: String,
    },
    /// The chat has settled on something the manager cannot accept, and it is
    /// still the chat's to put right. The delegation stands and the chat is
    /// told what is wrong.
    Unresolved { head_oid: String, reason: String },
    /// There is no longer a chat worktree to resolve anything in, so no
    /// further delegation could reach anybody.
    Invalid(String),
    Resolved {
        head_oid: String,
        range: ClassifiedRange,
        /// (repo_name, head_oid, base_oid)
        repositories: Vec<(String, String, String)>,
    },
}

/// The revision a chat's window handed back for a conflict delegated to it:
/// what the chat's own gate accepted, in SeedDesk and in each app
/// repository it works in.
#[derive(Clone, Copy, Debug)]
pub(super) struct HandedBackRevision<'a> {
    /// The chat's SeedDesk commit; `None` for a proposal that changes app
    /// repositories alone, whose chat has no SeedDesk work to hand back.
    pub(super) commit_oid: Option<&'a str>,
    pub(super) repositories: &'a [RepositoryCommit],
}

/// Read-only check of a chat worktree: requires a clean commit descending from both the accepted
/// proposal and integration commits (not necessarily their direct 2-parent merge, as post-merge
/// `make check` commits or renewals advance HEAD).
/// Re-classifies the resulting range like any proposal so conflict delegation cannot bypass checks.
pub(super) fn observe_chat_conflict_resolution(
    shared: &Shared,
    proposal: &ProposalRecord,
    integration_oid: &str,
    repositories: &[RepositoryCommit],
) -> Result<ChatConflictObservation> {
    observe_conflict_resolution(shared, proposal, integration_oid, repositories, None)
}

/// When `handed_back` is given, every worktree must stand exactly on that revision; if the chat
/// moved ahead, treat it as still working until its gate accepts the newer commit.
fn observe_conflict_resolution(
    shared: &Shared,
    proposal: &ProposalRecord,
    integration_oid: &str,
    repositories: &[RepositoryCommit],
    handed_back: Option<HandedBackRevision<'_>>,
) -> Result<ChatConflictObservation> {
    // A proposal whose SeedDesk commit is its base changes only app
    // repositories: its chat gated against canonical in a checkout it cannot
    // edit, and has nothing of SeedDesk's to merge.
    let seeddesk_part = proposal.base_oid != proposal.commit_oid;
    let head_after = if seeddesk_part {
        match observe_chat_worktree(shared, &proposal.worktree)? {
            WorktreeObservation::At(head) => head,
            WorktreeObservation::Pending => return Ok(ChatConflictObservation::Pending),
            WorktreeObservation::Invalid(reason) => {
                return Ok(ChatConflictObservation::Invalid(reason))
            }
        }
    } else {
        proposal.commit_oid.clone()
    };
    let mut repository_heads = Vec::new();
    for delegated in repositories {
        let Some(part) = proposal
            .repositories
            .iter()
            .find(|part| part.name == delegated.name)
        else {
            return Ok(ChatConflictObservation::Invalid(format!(
                "the conflict names the asset repository {}, which the proposal does not work in",
                delegated.name
            )));
        };
        match observe_repository_worktree(shared, &part.name, &part.worktree)? {
            WorktreeObservation::At(head) => repository_heads.push((part, delegated, head)),
            WorktreeObservation::Pending => return Ok(ChatConflictObservation::Pending),
            WorktreeObservation::Invalid(reason) => {
                return Ok(ChatConflictObservation::Invalid(format!(
                    "{}: {reason}",
                    delegated.name
                )))
            }
        }
    }
    if let Some(handed_back) = handed_back {
        let stands_on_it = (!seeddesk_part || handed_back.commit_oid == Some(head_after.as_str()))
            && repository_heads.iter().all(|(part, _, head)| {
                handed_back
                    .repositories
                    .iter()
                    .any(|named| named.name == part.name && named.oid == *head)
            });
        if !stands_on_it {
            return Ok(ChatConflictObservation::Pending);
        }
    }
    if head_after == proposal.commit_oid
        && repository_heads
            .iter()
            .all(|(part, _, head)| *head == part.commit_oid)
    {
        return Ok(ChatConflictObservation::Pending);
    }
    let (current_integration, current_repositories) = {
        let state = shared.lock_state()?;
        (
            state.persistent.integration.oid.clone().ok_or_else(|| {
                anyhow!("integration OID is missing while a chat owns a conflict")
            })?,
            delegated_repository_commits(&state.persistent.integration.repositories, proposal),
        )
    };
    let locations = shared.paths.asset_repositories.as_ref();
    let mut superseded = Vec::new();
    if !is_ancestor(
        &shared.paths.repository_root,
        integration_oid,
        &current_integration,
    )? {
        superseded.push(format!("delegated commit {integration_oid}"));
    }
    for (_, delegated, _) in &repository_heads {
        let current = current_repositories
            .iter()
            .find(|current| current.name == delegated.name);
        let still_contained = match (current, locations) {
            (Some(current), Some(locations)) => {
                let (_, clone) = existing_repository_clone(locations, &delegated.name)?;
                is_ancestor(&clone, &delegated.oid, &current.oid)?
            }
            _ => false,
        };
        if !still_contained {
            superseded.push(format!(
                "{}'s delegated commit {}",
                delegated.name, delegated.oid
            ));
        }
    }
    let head_key = conflict_head_key(&head_after, &repository_heads);
    if !superseded.is_empty() {
        return Ok(ChatConflictObservation::Superseded {
            head_oid: head_key,
            integration_oid: current_integration.clone(),
            repositories: current_repositories,
            reason: format!(
                "the integration queue no longer descends from {}, so accepting a merge of it would restore work the manager abandoned; the delegation is renewed against integration commit {current_integration}",
                superseded.join(" and ")
            ),
        });
    }
    if seeddesk_part {
        if !is_ancestor(
            &shared.paths.repository_root,
            &proposal.commit_oid,
            &head_after,
        )? {
            return Ok(ChatConflictObservation::Unresolved {
                head_oid: head_key,
                reason: format!(
                    "this chat's branch no longer contains accepted proposal commit {}, so the manager cannot tell what it approved from what replaced it",
                    proposal.commit_oid
                ),
            });
        }
        if !is_ancestor(&shared.paths.repository_root, integration_oid, &head_after)? {
            let reason = format!(
                "this chat committed {head_after} without merging delegated integration commit {integration_oid}"
            );
            return Ok(ChatConflictObservation::Unresolved {
                head_oid: head_key,
                reason,
            });
        }
    }
    let mut repository_paths = Vec::new();
    let mut resolved_repositories = Vec::new();
    for (part, delegated, head) in &repository_heads {
        let locations = repository_locations(shared)?;
        let (_, clone) = existing_repository_clone(locations, &part.name)?;
        if !is_ancestor(&clone, &part.commit_oid, head)? {
            return Ok(ChatConflictObservation::Unresolved {
                head_oid: head_key,
                reason: format!(
                    "this chat's branch in {} no longer contains accepted proposal commit {}, so the manager cannot tell what it approved from what replaced it",
                    part.name, part.commit_oid
                ),
            });
        }
        if !is_ancestor(&clone, &delegated.oid, head)? {
            return Ok(ChatConflictObservation::Unresolved {
                head_oid: head_key,
                reason: format!(
                    "this chat committed {head} in {} without merging that repository's delegated integration commit {}",
                    part.name, delegated.oid
                ),
            });
        }
        match classify_repository_range(
            &clone,
            &part.name,
            Some(&delegated.oid),
            head,
            "chat-owned conflict resolution",
        )? {
            Eligibility::Eligible(paths) => repository_paths.extend(paths),
            Eligibility::Ineligible(reason) => {
                return Ok(ChatConflictObservation::Unresolved {
                    head_oid: head_key,
                    reason,
                })
            }
        }
        resolved_repositories.push((part.name.clone(), head.clone(), delegated.oid.clone()));
    }
    let seeddesk_range = if seeddesk_part {
        match classify_chat_range(
            &shared.paths.repository_root,
            integration_oid,
            &head_after,
            "chat-owned conflict resolution",
        )? {
            Eligibility::Eligible(range) => range,
            Eligibility::Ineligible(reason) => {
                return Ok(ChatConflictObservation::Unresolved {
                    head_oid: head_key,
                    reason,
                })
            }
        }
    } else {
        ClassifiedRange {
            class: RangeClass::GenerationOnly,
            changed_paths: Vec::new(),
        }
    };
    let mut changed_paths = seeddesk_range.changed_paths.clone();
    changed_paths.extend(repository_paths.iter().cloned());
    let class = combined_range_class(seeddesk_range, &repository_paths);
    Ok(ChatConflictObservation::Resolved {
        head_oid: head_after,
        range: ClassifiedRange {
            class,
            changed_paths,
        },
        repositories: resolved_repositories,
    })
}

enum WorktreeObservation {
    /// It stands cleanly on this commit, and was not moving while it was read.
    At(String),
    Pending,
    Invalid(String),
}

/// Read-only worktree inspection: checks that the chat has settled before reading HEAD, so a
/// half-written mid-merge tree or moving delegation is never judged.
fn observe_chat_worktree(shared: &Shared, path: &Path) -> Result<WorktreeObservation> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
        Ok(_) => {
            return Ok(WorktreeObservation::Invalid(
                "the originating chat worktree is no longer a regular directory".to_owned(),
            ))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(WorktreeObservation::Pending)
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("inspect delegated conflict worktree {}", path.display()))
        }
    }
    let worktree = canonical_existing(path)?;
    if worktree != path {
        return Ok(WorktreeObservation::Invalid(
            "the originating chat worktree now resolves to a different path".to_owned(),
        ));
    }
    let tree = match open_chat_worktree(&shared.paths.git_common_directory, &worktree) {
        Ok(tree) => tree,
        Err(error) => {
            return Ok(WorktreeObservation::Invalid(format!(
                "the originating chat worktree is no longer part of this repository: {error:#}"
            )))
        }
    };
    observe_settled_head(&tree)
}

fn observe_repository_worktree(
    shared: &Shared,
    name: &str,
    path: &Path,
) -> Result<WorktreeObservation> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
        Ok(_) => {
            return Ok(WorktreeObservation::Invalid(
                "the chat's worktree there is no longer a regular directory".to_owned(),
            ))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(WorktreeObservation::Pending)
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("inspect delegated conflict worktree {}", path.display()))
        }
    }
    let worktree = canonical_existing(path)?;
    let (_, clone) = existing_repository_clone(repository_locations(shared)?, name)?;
    let tree = match open_clone_worktree(&worktree, &clone) {
        Ok(tree) => tree,
        Err(error) => {
            return Ok(WorktreeObservation::Invalid(format!(
                "the chat's worktree there is no longer a worktree of its repository's clone: \
                 {error:#}"
            )))
        }
    };
    observe_settled_head(&tree)
}

/// The commit the worktree `tree` stands on, once no Git operation is in
/// progress, nothing is uncommitted and `HEAD` did not move while it was read.
fn observe_settled_head(tree: &seeddesk_agent_git::AgentTree) -> Result<WorktreeObservation> {
    if agent_git_operation(tree)?.is_some() {
        return Ok(WorktreeObservation::Pending);
    }
    let head_before = agent_head(tree)?;
    if !agent_worktree_is_clean(tree)? {
        return Ok(WorktreeObservation::Pending);
    }
    let head_after = agent_head(tree)?;
    if head_before != head_after || agent_git_operation(tree)?.is_some() {
        return Ok(WorktreeObservation::Pending);
    }
    Ok(WorktreeObservation::At(head_after))
}

/// One string naming where every worktree of a conflict's chat stands, which
/// is what a renewal is told once per.
fn conflict_head_key(
    seeddesk_head: &str,
    repositories: &[(&ProposalRepository, &RepositoryCommit, String)],
) -> String {
    let mut key = seeddesk_head.to_owned();
    for (part, _, head) in repositories {
        key.push_str(&format!(" {}={head}", part.name));
    }
    key
}

/// Hand one standing conflict back to its chat again, under a fresh operation
/// identity carrying `reason`.
///
/// The operation identity is also the chat host's durable instruction
/// identity, so a new one is what makes the chat's agent read the delegation
/// a second time; repeating the old one is by design a no-op. It is renewed
/// once per distinct chat commit and delegated integration, so a chat which
/// stops somewhere the manager cannot accept is told exactly once, and a chat
/// still working is not interrupted by the same sentence every minute.
#[allow(clippy::too_many_arguments)]
fn renew_chat_conflict_delegation(
    shared: &Shared,
    proposal: &ProposalRecord,
    operation_id: &str,
    integration_oid: &str,
    renewed_integration_oid: &str,
    renewed_repositories: Vec<RepositoryCommit>,
    head_oid: &str,
    reason: &str,
) -> Result<bool> {
    let told = (head_oid.to_owned(), renewed_integration_oid.to_owned());
    if shared
        .conflict_notices
        .lock()
        .map_err(|_| anyhow!("merge-manager conflict notice lock was poisoned"))?
        .get(&proposal.proposal_id)
        == Some(&told)
    {
        return Ok(false);
    }
    let status = ProposalStatus::Conflict {
        operation_id: Uuid::new_v4().to_string(),
        integration_oid: renewed_integration_oid.to_owned(),
        notice: Some(bounded(reason)),
        repositories: renewed_repositories,
    };
    {
        let mut state = shared.lock_state()?;
        let current = find_proposal_mut(&mut state.persistent.proposals, &proposal.proposal_id)?;
        if !matches!(
            &current.status,
            ProposalStatus::Conflict {
                operation_id: durable_operation_id,
                integration_oid: durable_integration_oid,
                ..
            } if durable_operation_id == operation_id && durable_integration_oid == integration_oid
        ) || current.commit_oid != proposal.commit_oid
        {
            return Ok(false);
        }
        current.status = status.clone();
        shared.record_event_locked(
            &mut state,
            ManagerEventKind::ProposalStatusChanged {
                proposal_id: proposal.proposal_id.clone(),
                status,
            },
        )?;
        shared.record_event_locked(
            &mut state,
            ManagerEventKind::Diagnostic {
                message: bounded(&format!(
                    "Proposal {} was returned to its originating chat again: {reason}",
                    proposal.proposal_id
                )),
            },
        )?;
    }
    // Recorded only once the renewal is durable, so a delegation that changed
    // under this observation is told again rather than silently counted as
    // already answered.
    shared
        .conflict_notices
        .lock()
        .map_err(|_| anyhow!("merge-manager conflict notice lock was poisoned"))?
        .insert(proposal.proposal_id.clone(), told);
    shared.changed.notify_all();
    Ok(true)
}

/// Only sends notices; taking valid resolutions back early would race the chat's own gate.
pub(super) fn reconcile_chat_owned_conflicts(shared: &Shared) -> Result<bool> {
    let conflicts = shared
        .lock_state()?
        .persistent
        .proposals
        .iter()
        .filter_map(|proposal| {
            let ProposalStatus::Conflict {
                operation_id,
                integration_oid,
                repositories,
                ..
            } = &proposal.status
            else {
                return None;
            };
            Some((
                proposal.clone(),
                operation_id.clone(),
                integration_oid.clone(),
                repositories.clone(),
            ))
        })
        .collect::<Vec<_>>();
    // What a proposal was last told stops meaning anything the moment it is
    // no longer delegated, and a chat handed the same conflict later starts
    // the conversation over.
    if let Ok(mut notices) = shared.conflict_notices.lock() {
        notices.retain(|proposal_id, _| {
            conflicts
                .iter()
                .any(|(proposal, _, _, _)| proposal.proposal_id == *proposal_id)
        });
    }
    if conflicts.is_empty() {
        return Ok(false);
    }
    let _git_guard = shared
        .git_operation
        .lock()
        .map_err(|_| anyhow!("merge-manager Git lock was poisoned"))?;
    for (proposal, operation_id, integration_oid, delegated_repositories) in conflicts {
        let observation = observe_chat_conflict_resolution(
            shared,
            &proposal,
            &integration_oid,
            &delegated_repositories,
        )?;
        if matches!(
            observation,
            ChatConflictObservation::Pending | ChatConflictObservation::Resolved { .. }
        ) {
            continue;
        }
        if let ConflictSettlement::Changed(_) = settle_chat_conflict_locked(
            shared,
            &proposal,
            &operation_id,
            &integration_oid,
            delegated_repositories,
            observation,
        )? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Accepts a gate-approved conflict hand-back only if all chat worktrees stand cleanly on that
/// exact revision, without trusting the window for classification or validity.
/// Rejections return to the chat with a reason; errors leave the conflict intact for retry.
pub(super) fn hand_back_conflict_resolution(
    shared: &Shared,
    proposal_id: &str,
    operation_id: &str,
    chat_id: &str,
    expected_commit_oid: Option<&str>,
    expected_repositories: &[RepositoryCommit],
) -> Result<ActionResult> {
    validate_label(proposal_id, "proposal id")?;
    validate_label(operation_id, "conflict operation id")?;
    validate_label(chat_id, "chat id")?;
    let expected_commit_oid = expected_commit_oid
        .map(|oid| normalize_commit_oid(&shared.paths.repository_root, oid))
        .transpose()?;
    let _git_guard = shared
        .git_operation
        .lock()
        .map_err(|_| anyhow!("merge-manager Git lock was poisoned"))?;
    let (proposal, integration_oid, delegated_repositories) = {
        let state = shared.lock_state()?;
        let proposal = state
            .persistent
            .proposals
            .iter()
            .find(|proposal| proposal.proposal_id == proposal_id)
            .ok_or_else(|| anyhow!("unknown proposal {proposal_id}"))?;
        if proposal.chat_id != chat_id {
            bail!("proposal {proposal_id} came from another Mutator chat");
        }
        let ProposalStatus::Conflict {
            operation_id: delegated,
            integration_oid,
            repositories,
            ..
        } = &proposal.status
        else {
            bail!("proposal {proposal_id} is not waiting for its chat to resolve a conflict");
        };
        if delegated != operation_id {
            bail!(
                "proposal {proposal_id}'s conflict has been handed to its chat again since, as {delegated}"
            );
        }
        (
            proposal.clone(),
            integration_oid.clone(),
            repositories.clone(),
        )
    };
    let observation = observe_conflict_resolution(
        shared,
        &proposal,
        &integration_oid,
        &delegated_repositories,
        Some(HandedBackRevision {
            commit_oid: expected_commit_oid.as_deref(),
            repositories: expected_repositories,
        }),
    )?;
    if matches!(observation, ChatConflictObservation::Pending) {
        bail!(
            "the chat of proposal {proposal_id} does not stand cleanly on the revision it handed back, past its accepted proposal; it is handed back again once it does"
        );
    }
    match settle_chat_conflict_locked(
        shared,
        &proposal,
        operation_id,
        &integration_oid,
        delegated_repositories,
        observation,
    )? {
        ConflictSettlement::Changed(message) => {
            shared.wake("a chat handed back its gated conflict resolution")?;
            Ok((
                Some(proposal_id.to_owned()),
                Some(operation_id.to_owned()),
                message,
            ))
        }
        ConflictSettlement::Unchanged(message) => Ok((
            Some(proposal_id.to_owned()),
            Some(operation_id.to_owned()),
            message,
        )),
        ConflictSettlement::Retry(message) => bail!("{message}"),
    }
}

enum ConflictSettlement {
    /// The proposal's record changed: its resolution went back into the
    /// queue, its chat was handed the conflict again, or it stopped.
    Changed(String),
    /// Nothing changed, and asking again changes nothing until the chat
    /// does: it has already been told exactly this.
    Unchanged(String),
    /// Nothing changed, for a reason of the manager's own that asking again
    /// later may clear.
    Retry(String),
}

/// Caller holds `git_operation`.
fn settle_chat_conflict_locked(
    shared: &Shared,
    proposal: &ProposalRecord,
    operation_id: &str,
    integration_oid: &str,
    delegated_repositories: Vec<RepositoryCommit>,
    observation: ChatConflictObservation,
) -> Result<ConflictSettlement> {
    let renewal = |renewed: bool, reason: &str| {
        if renewed {
            ConflictSettlement::Changed(format!(
                "the conflict was handed to its chat again: {reason}"
            ))
        } else {
            ConflictSettlement::Unchanged(format!(
                "the chat has already been told why this cannot be taken back: {reason}"
            ))
        }
    };
    let (status, resolved, resolved_repositories) = match observation {
        ChatConflictObservation::Pending => {
            return Ok(ConflictSettlement::Unchanged(
                "the chat is still working on its conflict".to_owned(),
            ))
        }
        ChatConflictObservation::Superseded {
            head_oid,
            integration_oid: renewed_integration_oid,
            repositories: renewed_repositories,
            reason,
        } => {
            let renewed = renew_chat_conflict_delegation(
                shared,
                proposal,
                operation_id,
                integration_oid,
                &renewed_integration_oid,
                renewed_repositories,
                &head_oid,
                &reason,
            )?;
            return Ok(renewal(renewed, &reason));
        }
        ChatConflictObservation::Unresolved { head_oid, reason } => {
            let renewed = renew_chat_conflict_delegation(
                shared,
                proposal,
                operation_id,
                integration_oid,
                integration_oid,
                delegated_repositories,
                &head_oid,
                &reason,
            )?;
            return Ok(renewal(renewed, &reason));
        }
        ChatConflictObservation::Invalid(reason) => (
            ProposalStatus::Blocked {
                reason: format!(
                    "the chat-owned conflict can no longer be delegated to anybody: {reason}. Build and submit the chat's current clean revision as a new proposal when it is ready"
                ),
            },
            None,
            Vec::new(),
        ),
        ChatConflictObservation::Resolved {
            head_oid,
            range,
            repositories: resolved_repositories,
        } => {
            if let Err(error) = seeddesk_workflow::merge_history::resolved(
                &shared.paths.shared_state_directory,
                &proposal.commit_oid,
                integration_oid,
                &head_oid,
            ) {
                eprintln!("merge-manager could not record conflict resolution: {error:#}");
            }

            let root_code = root_code_the_resolution_adds(
                shared,
                integration_oid,
                &head_oid,
                &proposal.base_oid,
                &proposal.commit_oid,
                &range.changed_paths,
            )?;
            if proposal.documentation_only && !matches!(range.class, RangeClass::DocumentationOnly)
            {
                (
                    ProposalStatus::Blocked {
                        reason: "the conflict resolution is no longer Markdown-only and requires a fresh proposal approval. Run the chat's build and submit its current revision as a new proposal".to_owned(),
                    },
                    None,
                    Vec::new(),
                )
            } else if let Some(root) = root_code {
                // The person's root-code stop holds root code nobody pressed
                // for, whatever the model: the earlier approval covered the
                // approved revision, not what the resolution added to it.
                (
                    ProposalStatus::Blocked {
                        reason: format!(
                            "the conflict resolution changed {} beyond the approved revision and requires a fresh human approval. Run the chat's build and submit its current revision as a new proposal",
                            root_code_hold_description(&root)
                        ),
                    },
                    None,
                    Vec::new(),
                )
            } else {
                let stable = matches!(range.class, RangeClass::StableBoundary { .. });
                let acceptance_paths = range
                    .changed_paths
                    .iter()
                    .filter(|path| judges_its_own_acceptance(path))
                    .cloned()
                    .collect::<Vec<_>>();
                let needs_a_person = acceptance_paths
                    .iter()
                    .any(|path| needs_a_person_whatever_the_model(path));
                let needs_decision = needs_a_person
                    || (!proposal.model.is_flagship()
                        && (!acceptance_paths.is_empty() || (proposal.hot_reloadable && stable)));
                if needs_decision {
                    let mut reasons = Vec::new();
                    if needs_a_person {
                        if acceptance_paths.iter().any(|path| seeddesk_workflow::merge_manager_protocol::is_dependency_audit_path(path)) {
                            reasons.push("dependency audits, which need your approval after reviewing the named crates' code".to_owned());
                        }
                        if acceptance_paths.iter().any(|path| needs_a_person_whatever_the_model(path) && !seeddesk_workflow::merge_manager_protocol::is_dependency_audit_path(path)) {
                            reasons.push("the third-party license policy, an app's own license exceptions or an asset repository's own settings, which only a person may change".to_owned());
                        }
                    }
                    if proposal.hot_reloadable && stable {
                        reasons.push("stable SeedDesk code".to_owned());
                    }
                    if !acceptance_paths.is_empty() {
                        reasons.push(format!(
                            "its own build or test judge ({})",
                            acceptance_paths.join(", ")
                        ));
                    }
                    (
                        ProposalStatus::Blocked {
                            reason: format!(
                                "the conflict resolution changed {} and its model requires a fresh human approval. Run the chat's build and submit its current revision as a new proposal",
                                reasons.join(" and ")
                            ),
                        },
                        None,
                        Vec::new(),
                    )
                } else {
                    (
                        ProposalStatus::Queued,
                        Some((head_oid, stable)),
                        resolved_repositories,
                    )
                }
            }
        }
    };
    if let Some((name, head, _)) = resolved_repositories.first() {
        let rooted = resolved_repositories
            .iter()
            .try_for_each(|(name, head, _)| {
                let locations = repository_locations(shared)?;
                let (_, clone) = existing_repository_clone(locations, name)?;
                ensure_repository_proposal_reference(shared, &clone, head)
            });
        if let Err(error) = rooted {
            let reason = bounded(&format!(
                "the resolved commit {head} in {name} could not be given its retention reference: {error:#}; the originating chat remains in Conflict until its resolution is handed back again"
            ));
            shared.record_event(ManagerEventKind::Waiting {
                reason: reason.clone(),
            })?;
            return Ok(ConflictSettlement::Retry(reason));
        }
    }
    if let Some((head_oid, _)) = &resolved {
        if let Err(error) = ensure_proposal_reference(&shared.paths.repository_root, head_oid) {
            let reason = bounded(&format!(
                "the resolved proposal commit {head_oid} could not be given its retention reference: {error:#}; the originating chat remains in Conflict until its resolution is handed back again"
            ));
            shared.record_event(ManagerEventKind::Waiting {
                reason: reason.clone(),
            })?;
            return Ok(ConflictSettlement::Retry(reason));
        }
    }
    let message = {
        let mut state = shared.lock_state()?;
        let current = find_proposal_mut(&mut state.persistent.proposals, &proposal.proposal_id)?;
        if current.commit_oid != proposal.commit_oid
            || current.base_oid != proposal.base_oid
            || !matches!(
                &current.status,
                ProposalStatus::Conflict {
                    operation_id: durable_operation_id,
                    integration_oid: durable_integration_oid,
                    ..
                } if durable_operation_id == operation_id
                    && durable_integration_oid == integration_oid
            )
        {
            return Ok(ConflictSettlement::Retry(format!(
                "proposal {} changed while its conflict resolution was being read",
                proposal.proposal_id
            )));
        }
        for (name, head, base) in &resolved_repositories {
            if let Some(part) = current
                .repositories
                .iter_mut()
                .find(|part| &part.name == name)
            {
                part.base_oid = Some(base.clone());
                part.commit_oid = head.clone();
            }
        }
        if let Some((head_oid, stable)) = resolved {
            if current.base_oid != current.commit_oid {
                current.base_oid = integration_oid.to_owned();
                current.commit_oid = head_oid;
            }
            if current.hot_reloadable && stable {
                // Trusted repair may cross the stable boundary: retire stale pre-repair preview
                // evidence (`hot_reloadable = false` and clear approval tokens) while keeping the
                // original approval plus repair delegation as authority.
                current.hot_reloadable = false;
                current.approval_candidate_id = None;
                current.approval_activation_token = None;
            }
        }
        let message = match &status {
            ProposalStatus::Queued => format!(
                "The originating chat handed back its gated resolution of proposal {} against integration {integration_oid}; it returned to the queue at {}",
                proposal.proposal_id, current.commit_oid
            ),
            ProposalStatus::Blocked { reason } => format!(
                "Proposal {} stopped instead of taking its chat-owned conflict resolution back: {reason}",
                proposal.proposal_id
            ),
            _ => unreachable!("a settled conflict is queued or blocked"),
        };
        // Intentionally leaves `phase` untouched: a hand-back can arrive while the manager's gate
        // or landing is running, and the subsequent wake re-reads the queue.
        current.status = status.clone();
        shared.record_event_locked(
            &mut state,
            ManagerEventKind::ProposalStatusChanged {
                proposal_id: proposal.proposal_id.clone(),
                status,
            },
        )?;
        shared.record_event_locked(
            &mut state,
            ManagerEventKind::Diagnostic {
                message: bounded(&message),
            },
        )?;
        message
    };
    shared.changed.notify_all();
    Ok(ConflictSettlement::Changed(message))
}
