//! The asset repositories' part of the manager's work.
//!
//! A proposal names a base and a tip in each asset repository its chat worked
//! in, beside SeedDesk's own (`ProposalRecord::repositories`). The manager
//! integrates each repository on its own: an integration commit of its own,
//! in a detached worktree of the repository's clone below the manager's
//! state directory, published in the clone at the manager's
//! [`landing::integration_reference`] for chats to merge in. Its gates name
//! those worktrees in their host input, each compared with where the clone's
//! branch stood when the integration last took it in or landed on it.
//!
//! The persisted [`RepositoryIntegration`] is the truth and every worktree is
//! scratch: each operation first brings the worktree back to exactly the
//! recorded commit, so a manager that stopped in the middle of a merge simply
//! starts it over, and a record changes only once its merge succeeded.
//!
//! A landing lands the repositories first, each by fast-forwarding its
//! clone's checked-out branch under the clone's maintenance lock, then
//! SeedDesk's canonical branch: canonical never names an app a repository has
//! not landed yet. A record of the commit being landed is written before the
//! branch moves, so an interrupted landing is settled from the clone. The
//! guardian's builder sees the clone's branch move and rebuilds and installs
//! the changed apps by itself.
//!
//! While the person's **Push landed work to origin** setting is on
//! (`seeddesk_workflow::origin_push`), what landed is then pushed to the
//! repository's remote; while it is off, nothing is. A push that fails
//! changes nothing but the repository's `push` report in the status; the
//! manager fetches, so what the remote gained meanwhile is merged in, and
//! tries again later, and the next push that succeeds sends the whole branch.
//! While a repository has work to land, or to push while pushing is on, the
//! manager holds its clone with a `landing` hold, so taking the repository off
//! the list never deletes it meanwhile. With pushing off, landed work the
//! remote has not received lives only in the clone once that hold is gone:
//! retiring the clone then waits for the person to confirm deleting it
//! (`seeddesk_asset_repositories::local_work`).
//!
//! Commits that appear on the clone's branch from elsewhere, or on its remote
//! (fetched into `refs/remotes/origin/` by the guardian, never into the
//! branch), are merged into the repository's integration the way a newer
//! canonical is merged into SeedDesk's, gated with it, and landed like any
//! other integration commit. A conflict there becomes an automatic repair
//! whose chat works in that repository.

use super::*;
use seeddesk_asset_repositories::{
    configuration, credentials,
    holds::{self, Binding, HoldKind, HoldOutcome},
    landing,
    lock::{self, LockPurpose, Wait},
    remote, status, Locations, RepositoryName,
};

pub(super) const REPOSITORY_WORKTREES_DIRECTORY: &str = "app-repositories";

pub(super) const NETWORK_GIT_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// How long a failed push waits before it is tried again, unless a landing
/// comes first.
pub(super) const PUSH_RETRY_INTERVAL: Duration = Duration::from_secs(10 * 60);

pub(super) fn repository_key(shared: &Shared) -> String {
    landing::manager_key(&shared.paths.git_common_directory)
}

pub(super) fn repository_locations(shared: &Shared) -> Result<&Locations> {
    shared.paths.asset_repositories.as_ref().ok_or_else(|| {
        anyhow!("the asset repositories of the person this manager runs for cannot be found")
    })
}

pub(super) fn repository_clone(
    locations: &Locations,
    name: &str,
) -> Result<(RepositoryName, PathBuf)> {
    let parsed = RepositoryName::parse(name)
        .map_err(|error| anyhow!("{name:?} is not an asset repository's name: {error}"))?;
    let clone = locations.clone_directory(&parsed);
    Ok((parsed, clone))
}

/// Whether `name` is currently configured as an external asset repository.
/// External repositories are never auto-merged, validated, landed, or pushed
/// by the merge manager.
fn is_external_repository(locations: &Locations, name: &str) -> bool {
    configuration::read(locations).is_ok_and(|configuration| {
        configuration
            .repositories
            .iter()
            .any(|entry| entry.name.as_str() == name && entry.trust.is_external())
    })
}

/// The clone of `name`, which must exist: a finished clone holds `.git`.
pub(super) fn existing_repository_clone(
    locations: &Locations,
    name: &str,
) -> Result<(RepositoryName, PathBuf)> {
    let (parsed, clone) = repository_clone(locations, name)?;
    match fs::symlink_metadata(clone.join(".git")) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
        _ => bail!("the asset repository {name} has no clone"),
    }
    Ok((parsed, canonical_existing(&clone)?))
}

pub(super) fn repository_worktree_path(shared: &Shared, name: &str) -> PathBuf {
    shared
        .paths
        .state_directory
        .join(REPOSITORY_WORKTREES_DIRECTORY)
        .join(name)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CloneObservation {
    pub(super) branch: String,
    pub(super) head: Option<String>,
    pub(super) clean: bool,
    /// What the guardian last fetched for that branch from the remote.
    pub(super) upstream: Option<String>,
}

pub(super) fn observe_clone(clone: &Path) -> Result<CloneObservation> {
    let branch = run_git(clone, ["symbolic-ref", "--quiet", "--short", "HEAD"])?;
    if !branch.status.success() {
        bail!("the clone {} is not on a branch", clone.display());
    }
    let branch = branch.stdout.trim().to_owned();
    let head = optional_commit(clone, "HEAD")?;
    let clean = worktree_is_clean(clone)?;
    let upstream = optional_commit(clone, &landing::upstream_reference(&branch))?;
    Ok(CloneObservation {
        branch,
        head,
        clean,
        upstream,
    })
}

pub(super) fn optional_commit(repository: &Path, reference: &str) -> Result<Option<String>> {
    let expression = format!("{reference}^{{commit}}");
    let output = run_git(
        repository,
        ["rev-parse", "--verify", "--quiet", expression.as_str()],
    )?;
    match output.status.code() {
        Some(0) => {
            let oid = output.stdout.trim();
            validate_commit_oid_syntax(oid)?;
            Ok(Some(oid.to_owned()))
        }
        Some(1) if output.stdout.trim().is_empty() => Ok(None),
        _ => bail!(
            "read {reference} in {}: {}",
            repository.display(),
            summarize_git_output(&output)
        ),
    }
}

/// Whether `ancestor` is contained in `descendant`, where `None` is a branch
/// with no commit: nothing contains a commit but a commit, and nothing is
/// contained in nothing but nothing.
pub(super) fn contains(
    clone: &Path,
    descendant: Option<&str>,
    ancestor: Option<&str>,
) -> Result<bool> {
    match (ancestor, descendant) {
        (None, _) => Ok(true),
        (Some(_), None) => Ok(false),
        (Some(ancestor), Some(descendant)) => is_ancestor(clone, ancestor, descendant),
    }
}

/// `worktree` opened as a worktree of the clone at `clone`, without asking
/// Git where its repository is.
pub(super) fn open_clone_worktree(
    worktree: &Path,
    clone: &Path,
) -> Result<seeddesk_agent_git::AgentTree> {
    open_chat_worktree(&canonical_existing(&clone.join(".git"))?, worktree)
}

fn worktree_belongs_to(worktree: &Path, clone: &Path) -> Result<bool> {
    Ok(open_clone_worktree(worktree, clone).is_ok())
}

/// Whether `worktree` is one of `clone`'s worktrees, with its own `.git`
/// pointer, rather than a directory Git would find another repository from.
fn usable_repository_worktree(worktree: &Path, clone: &Path) -> Result<bool> {
    let directory = fs::symlink_metadata(worktree)
        .is_ok_and(|metadata| metadata.is_dir() && !metadata.file_type().is_symlink());
    let pointer = fs::symlink_metadata(worktree.join(".git"))
        .is_ok_and(|metadata| metadata.is_file() && !metadata.file_type().is_symlink());
    Ok(directory && pointer && worktree_belongs_to(worktree, clone)?)
}

/// Bring the manager's worktree of `clone` at `worktree` to exactly `oid`,
/// with nothing beside it: abandon whatever an interrupted merge left, and
/// make the worktree again when it is missing or not this clone's.
pub(super) fn reset_repository_worktree(
    shared: &Shared,
    clone: &Path,
    worktree: &Path,
    oid: &str,
) -> Result<()> {
    if !worktree.starts_with(
        shared
            .paths
            .state_directory
            .join(REPOSITORY_WORKTREES_DIRECTORY),
    ) {
        bail!(
            "refusing to use {} as an asset repository integration worktree outside the manager's state",
            worktree.display()
        );
    }
    if !usable_repository_worktree(worktree, clone)? {
        recreate_repository_worktree(clone, worktree, oid)?;
    } else {
        abort_operation_if_present(worktree, GitOperationKind::MergeRepository)?;
        git_success(
            worktree,
            ["reset", "--hard", "--quiet", oid],
            "bring an asset repository integration worktree to its exact commit",
        )?;
        git_success(
            worktree,
            ["clean", "-ffdxq"],
            "remove what was left beside an asset repository integration commit",
        )?;
    }
    let head = git_stdout(worktree, ["rev-parse", "HEAD"])?;
    if head != oid || !worktree_is_clean(worktree)? {
        bail!(
            "the asset repository integration worktree {} stands at {head}, not cleanly at {oid}",
            worktree.display()
        );
    }
    Ok(())
}

fn recreate_repository_worktree(clone: &Path, worktree: &Path, oid: &str) -> Result<()> {
    match fs::symlink_metadata(worktree) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            fs::remove_file(worktree).with_context(|| format!("remove {}", worktree.display()))?;
        }
        Ok(_) => {
            fs::remove_dir_all(worktree)
                .with_context(|| format!("remove {}", worktree.display()))?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).with_context(|| format!("inspect {}", worktree.display())),
    }
    if let Some(parent) = worktree.parent() {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    git_success(
        clone,
        ["worktree", "prune"],
        "prune an asset repository's stale worktree records",
    )?;
    let output = run_git_os(
        clone,
        [
            OsString::from("worktree"),
            OsString::from("add"),
            OsString::from("--detach"),
            OsString::from("--quiet"),
            worktree.as_os_str().to_os_string(),
            OsString::from(oid),
        ],
    )?;
    require_git_success(&output, "create an asset repository integration worktree")
}

/// Remove the manager's worktree of `clone`, once nothing is integrated
/// there any more. What cannot be removed is left for the next time.
fn remove_repository_worktree(clone: &Path, worktree: &Path) {
    if fs::symlink_metadata(worktree).is_err() {
        return;
    }
    let _ = run_git_os(
        clone,
        [
            OsString::from("worktree"),
            OsString::from("remove"),
            OsString::from("--force"),
            worktree.as_os_str().to_os_string(),
        ],
    );
    if fs::symlink_metadata(worktree).is_ok() {
        let _ = fs::remove_dir_all(worktree);
    }
    let _ = run_git(clone, ["worktree", "prune"]);
}

/// Hold the clone of `name` for this manager's landings, for as long as it
/// has work there to land or push.
fn hold_for_landing(shared: &Shared, locations: &Locations, name: &RepositoryName) -> Result<()> {
    match holds::hold(
        locations,
        name,
        HoldKind::Landing,
        &landing::landing_holder(&repository_key(shared)),
        Binding::Durable,
        unix_millis(),
    )
    .with_context(|| format!("hold {name}'s clone for this manager's landings"))?
    {
        HoldOutcome::Held => Ok(()),
        HoldOutcome::NoClone => bail!("the asset repository {name} has no clone"),
    }
}

fn release_landing_hold(shared: &Shared, locations: &Locations, name: &RepositoryName) {
    if let Err(error) = holds::release(
        locations,
        name,
        HoldKind::Landing,
        &landing::landing_holder(&repository_key(shared)),
    ) {
        eprintln!("merge-manager could not release its landing hold on {name}: {error}");
    }
}

fn new_repository_integration(
    shared: &Shared,
    name: &str,
    clone: &CloneObservation,
) -> RepositoryIntegration {
    RepositoryIntegration {
        name: name.to_owned(),
        branch: clone.branch.clone(),
        reference: landing::integration_reference(&repository_key(shared)),
        worktree: repository_worktree_path(shared, name),
        base_oid: clone.head.clone(),
        oid: clone.head.clone(),
        validated_oid: None,
        landing_oid: None,
        unpushed_oid: None,
        push_failed_unix_ms: None,
    }
}

pub(super) fn repository_integration<'a>(
    state: &'a PersistentState,
    name: &str,
) -> Option<&'a RepositoryIntegration> {
    state
        .integration
        .repositories
        .iter()
        .find(|integration| integration.name == name)
}

pub(super) fn store_repository_integration(
    state: &mut PersistentState,
    integration: RepositoryIntegration,
) {
    match state
        .integration
        .repositories
        .iter_mut()
        .find(|existing| existing.name == integration.name)
    {
        Some(existing) => *existing = integration,
        None => state.integration.repositories.push(integration),
    }
}

/// Publish the recorded integration commit in the clone for chats to merge.
fn publish_repository_integration(clone: &Path, integration: &RepositoryIntegration) -> Result<()> {
    match &integration.oid {
        Some(oid) => {
            update_ref(
                clone,
                &seeddesk_workflow::chat_range::accounted_reference(oid)?,
                oid,
            )?;
            update_ref(clone, &integration.reference, oid)
        }
        None => Ok(()),
    }
}

/// Root `oid` in `clone` until the proposal or repair naming it is done, so
/// Git never prunes work the manager still has to integrate.
pub(super) fn ensure_repository_proposal_reference(
    shared: &Shared,
    clone: &Path,
    oid: &str,
) -> Result<()> {
    let normalized = normalize_commit_oid(clone, oid)?;
    if normalized != oid {
        bail!("asset repository commit {oid} is not stored in canonical Git form");
    }
    let reference = landing::proposal_reference(&repository_key(shared), oid);
    match exact_reference_oid(clone, &reference)? {
        Some(existing) if existing == oid => Ok(()),
        Some(existing) => bail!("{reference} points to {existing}, not {oid}"),
        None => update_ref(clone, &reference, oid),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RepositoryMerge {
    Merged(String),
    AlreadyContained,
    /// Git stopped on conflicts; the worktree is back at the integration.
    Conflict,
}

/// Merge `incoming` into `integration` in the manager's worktree, the way a
/// proposal or a newer canonical is merged into SeedDesk's. Nothing durable
/// changes: the caller records the result.
pub(super) fn merge_into_repository_integration(
    shared: &Shared,
    clone: &Path,
    integration: &RepositoryIntegration,
    incoming: &str,
    source: MergeCommitSource,
) -> Result<RepositoryMerge> {
    let Some(current) = integration.oid.as_deref() else {
        // A repository with no commit yet takes the first one whole.
        reset_repository_worktree(shared, clone, &integration.worktree, incoming)?;
        return Ok(RepositoryMerge::Merged(incoming.to_owned()));
    };
    if is_ancestor(clone, incoming, current)? {
        return Ok(RepositoryMerge::AlreadyContained);
    }
    reset_repository_worktree(shared, clone, &integration.worktree, current)?;
    let message =
        synthesized_merge_commit_message(&integration.worktree, current, incoming, source);
    let output = run_git_with_environment(
        &integration.worktree,
        [
            "merge",
            "--ff",
            "--no-autostash",
            "--no-progress",
            "--no-edit",
            "--allow-unrelated-histories",
            "-m",
            &message,
            incoming,
        ],
        [
            ("GIT_EDITOR", "true"),
            ("GIT_AUTHOR_NAME", "SeedDesk Merge Manager"),
            ("GIT_AUTHOR_EMAIL", "merge-manager@seeddesk.invalid"),
        ],
    )?;
    if !output.status.success() {
        let conflicted =
            operation_in_progress(&integration.worktree, GitOperationKind::MergeRepository)?
                && merge_has_unmerged_entries(&integration.worktree)?;
        reset_repository_worktree(shared, clone, &integration.worktree, current)?;
        if conflicted {
            return Ok(RepositoryMerge::Conflict);
        }
        bail!(
            "merging {incoming} into {}'s integration {current} failed without a conflict: {}",
            integration.name,
            summarize_git_output(&output)
        );
    }
    let resulting = git_stdout(&integration.worktree, ["rev-parse", "HEAD"])?;
    if !is_ancestor(clone, current, &resulting)? || !is_ancestor(clone, incoming, &resulting)? {
        bail!(
            "{}'s merge result {resulting} does not contain both {current} and {incoming}",
            integration.name
        );
    }
    Ok(RepositoryMerge::Merged(resulting))
}

pub(super) enum ProposalRepositoriesMerge {
    /// Every repository's integration with the proposal's work in it, to be
    /// recorded together with SeedDesk's.
    Merged(Vec<RepositoryIntegration>),
    /// Merging into `repository` conflicted. `before` is every repository's
    /// integration as it stood, to be recorded instead.
    Conflict {
        repository: String,
        before: Vec<RepositoryIntegration>,
    },
    /// Merging into a repository changed files outside the proposal's approved
    /// class. `before` is every repository's integration as it stood, to be
    /// recorded instead.
    Refused {
        refusal: ClassRefusal,
        before: Vec<RepositoryIntegration>,
    },
}

/// Complete `before` with the earlier recorded integration of any repository
/// `proposal` names that was not reached before a conflict or refusal.
fn complete_before_integrations(
    proposal: &ProposalRecord,
    recorded: &[RepositoryIntegration],
    before: &mut Vec<RepositoryIntegration>,
) {
    for other in &proposal.repositories {
        if before
            .iter()
            .all(|integration| integration.name != other.name)
        {
            if let Some(existing) = recorded
                .iter()
                .find(|integration| integration.name == other.name)
            {
                before.push(existing.clone());
            }
        }
    }
}

/// Merge each of `proposal`'s repository commits into that repository's
/// integration. The caller holds `git_operation` and records the answer.
pub(super) fn merge_proposal_repositories(
    shared: &Shared,
    proposal: &ProposalRecord,
) -> Result<ProposalRepositoriesMerge> {
    if proposal.repositories.is_empty() {
        return Ok(ProposalRepositoriesMerge::Merged(Vec::new()));
    }
    let locations = repository_locations(shared)?;
    let recorded = shared
        .lock_state()?
        .persistent
        .integration
        .repositories
        .clone();
    let mut before = Vec::new();
    let mut merged = Vec::new();
    for part in &proposal.repositories {
        let (name, clone) = existing_repository_clone(locations, &part.name)?;
        let integration = match recorded
            .iter()
            .find(|integration| integration.name == part.name)
        {
            Some(existing) => existing.clone(),
            None => {
                let observed = observe_clone(&clone)?;
                hold_for_landing(shared, locations, &name)?;
                new_repository_integration(shared, &part.name, &observed)
            }
        };
        before.push(integration.clone());
        match merge_into_repository_integration(
            shared,
            &clone,
            &integration,
            &part.commit_oid,
            MergeCommitSource::Proposal,
        )? {
            RepositoryMerge::Merged(oid) => {
                if proposal.documentation_only {
                    let earlier = match integration.oid.as_deref() {
                        Some(earlier) => earlier.to_owned(),
                        None => git_stdout(&clone, ["hash-object", "-t", "tree", "/dev/null"])?,
                    };
                    if let Some(refusal) = beyond_approved_markdown(
                        &clone,
                        &earlier,
                        &oid,
                        &format!("merged asset repository {}", part.name),
                    )? {
                        if let Some(current) = integration.oid.as_deref() {
                            reset_repository_worktree(
                                shared,
                                &clone,
                                &integration.worktree,
                                current,
                            )?;
                        }
                        complete_before_integrations(proposal, &recorded, &mut before);
                        return Ok(ProposalRepositoriesMerge::Refused { refusal, before });
                    }
                }
                merged.push(RepositoryIntegration {
                    oid: Some(oid),
                    ..integration
                });
            }
            RepositoryMerge::AlreadyContained => merged.push(integration),
            RepositoryMerge::Conflict => {
                // Whatever this proposal already merged elsewhere is dropped
                // with it; the next operation there starts from the record.
                complete_before_integrations(proposal, &recorded, &mut before);
                return Ok(ProposalRepositoriesMerge::Conflict {
                    repository: part.name.clone(),
                    before,
                });
            }
        }
    }
    Ok(ProposalRepositoriesMerge::Merged(merged))
}

pub(super) fn record_repository_integrations(
    shared: &Shared,
    integrations: Vec<RepositoryIntegration>,
) -> Result<()> {
    if integrations.is_empty() {
        return Ok(());
    }
    let locations = repository_locations(shared)?;
    for integration in &integrations {
        let (_, clone) = existing_repository_clone(locations, &integration.name)?;
        publish_repository_integration(&clone, integration)?;
    }
    let mut state = shared.lock_state()?;
    for integration in integrations {
        store_repository_integration(&mut state.persistent, integration);
    }
    shared.persist_locked(&state)
}

/// The integration commit of each of `proposal`'s repositories, for a chat
/// resolving a conflict to merge into its worktree there.
pub(super) fn delegated_repository_commits(
    integrations: &[RepositoryIntegration],
    proposal: &ProposalRecord,
) -> Vec<RepositoryCommit> {
    proposal
        .repositories
        .iter()
        .filter_map(|part| {
            let integration = integrations
                .iter()
                .find(|integration| integration.name == part.name)?;
            Some(RepositoryCommit {
                name: part.name.clone(),
                oid: integration.oid.clone()?,
            })
        })
        .collect()
}

pub(super) fn proposal_repositories_landed(
    shared: &Shared,
    proposal: &ProposalRecord,
) -> Result<bool> {
    if proposal.repositories.is_empty() {
        return Ok(true);
    }
    let locations = repository_locations(shared)?;
    for part in &proposal.repositories {
        let (_, clone) = existing_repository_clone(locations, &part.name)?;
        let head = optional_commit(&clone, "HEAD")?;
        if !contains(&clone, head.as_deref(), Some(&part.commit_oid))? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The changed paths of one repository's range, as the job model names
/// them: below `app-repositories/<name>/`.
pub(super) fn composed_repository_paths(name: &str, paths: Vec<String>) -> Vec<String> {
    paths
        .into_iter()
        .map(|path| format!("app-repositories/{name}/{path}"))
        .collect()
}

/// Classifies one repository's changed paths and refuses invalid proposal inputs; asset
/// repositories are never part of what a running SeedDesk is built from, so nothing in them crosses
/// the stable boundary.
pub(super) fn classify_repository_range(
    clone: &Path,
    name: &str,
    base_oid: Option<&str>,
    commit_oid: &str,
    label: &str,
) -> Result<Eligibility<Vec<String>>> {
    let base = match base_oid {
        Some(base) => base.to_owned(),
        // A repository that had no commit: everything is the chat's.
        None => git_stdout(clone, ["hash-object", "-t", "tree", "/dev/null"])?,
    };
    let merged_in = match base_oid {
        Some(base) => seeddesk_workflow::chat_range::merged_in_commits(
            &seeddesk_workflow::chat_range::RepositoryGit::at(clone),
            base,
            commit_oid,
            None,
        )
        .with_context(|| format!("read what {label} merged into its own line"))?,
        None => Vec::new(),
    };
    Ok(
        match classify_plain_range(clone, &base, commit_oid, label, &merged_in)? {
            Eligibility::Eligible(paths) => {
                Eligibility::Eligible(composed_repository_paths(name, paths))
            }
            Eligibility::Ineligible(reason) => Eligibility::Ineligible(format!("{name}: {reason}")),
        },
    )
}

pub(super) struct CheckedRepositories {
    pub(super) repositories: Vec<ProposalRepository>,
    pub(super) changed_paths: Vec<String>,
}

/// Checks each submitted repository's worktree ownership, clean tip, and base ancestry, classifies
/// its range here rather than trusting the chat, and roots each tip in its clone before returning.
pub(super) fn check_proposal_repositories(
    shared: &Shared,
    submitted: &[ProposalRepository],
) -> Result<Eligibility<CheckedRepositories>> {
    let mut checked = CheckedRepositories {
        repositories: Vec::new(),
        changed_paths: Vec::new(),
    };
    if submitted.is_empty() {
        return Ok(Eligibility::Eligible(checked));
    }
    ensure!(
        submitted.len() <= configuration::MAX_REPOSITORIES,
        "a proposal names at most {} asset repositories",
        configuration::MAX_REPOSITORIES
    );
    let locations = repository_locations(shared)?;
    for (index, part) in submitted.iter().enumerate() {
        ensure!(
            submitted[..index]
                .iter()
                .all(|earlier| earlier.name != part.name),
            "the proposal names the asset repository {} twice",
            part.name
        );
        let (_, clone) = existing_repository_clone(locations, &part.name)?;
        ensure!(
            !is_external_repository(locations, &part.name),
            "the asset repository {} is configured as external and cannot be integrated or landed by the merge manager",
            part.name
        );
        ensure!(
            part.worktree.is_absolute(),
            "the proposal's worktree in {} must be absolute",
            part.name
        );
        let worktree = canonical_existing(&part.worktree)?;
        let tree = open_clone_worktree(&worktree, &clone).with_context(|| {
            format!(
                "{} is not a worktree of {}'s clone",
                worktree.display(),
                part.name
            )
        })?;
        let base_oid = part
            .base_oid
            .as_deref()
            .map(|base| normalize_commit_oid(&clone, base))
            .transpose()?;
        let commit_oid = normalize_commit_oid(&clone, &part.commit_oid)?;
        let head = agent_head(&tree)?;
        ensure!(
            head == commit_oid,
            "the chat's worktree in {} is at {head}, not submitted commit {commit_oid}",
            part.name
        );
        require_agent_worktree_clean(&tree, &format!("the chat's worktree in {}", part.name))?;
        if let Some(base) = &base_oid {
            ensure!(
                is_ancestor(&clone, base, &commit_oid)?,
                "{}'s base {base} is not an ancestor of {commit_oid}",
                part.name
            );
        }
        match classify_repository_range(
            &clone,
            &part.name,
            base_oid.as_deref(),
            &commit_oid,
            "submitted proposal",
        )? {
            Eligibility::Eligible(paths) => checked.changed_paths.extend(paths),
            Eligibility::Ineligible(reason) => return Ok(Eligibility::Ineligible(reason)),
        }
        ensure_repository_proposal_reference(shared, &clone, &commit_oid)?;
        checked.repositories.push(ProposalRepository {
            name: part.name.clone(),
            worktree,
            base_oid,
            commit_oid,
        });
    }
    Ok(Eligibility::Eligible(checked))
}

/// Classifies a whole chat's range using the same rule as the Mutator's `with_app_work`: SeedDesk
/// stable-boundary changes stay stable-boundary, all-Markdown changes are docs, and other
/// repository changes preview by replacing apps.
pub(super) fn combined_range_class(
    seeddesk: ClassifiedRange,
    repository_paths: &[String],
) -> RangeClass {
    if repository_paths.is_empty() {
        return seeddesk.class;
    }
    match seeddesk.class {
        RangeClass::StableBoundary { stable_paths } => RangeClass::StableBoundary { stable_paths },
        RangeClass::DocumentationOnly
            if repository_paths
                .iter()
                .all(|path| repository_apps::is_markdown_path(path)) =>
        {
            RangeClass::DocumentationOnly
        }
        RangeClass::GenerationOnly
            if seeddesk.changed_paths.is_empty()
                && repository_paths
                    .iter()
                    .all(|path| repository_apps::is_markdown_path(path)) =>
        {
            RangeClass::DocumentationOnly
        }
        RangeClass::DocumentationOnly | RangeClass::GenerationOnly => RangeClass::GenerationOnly,
    }
}

/// Every repository the gate of the current integration reads from the
/// manager's worktree rather than from its clone, as the host input names
/// it.
pub(super) fn integrated_host_repositories(
    integrations: &[RepositoryIntegration],
) -> Vec<seeddesk_asset_repositories::HostRepository> {
    integrations
        .iter()
        .filter(|integration| integration.oid.is_some())
        .filter_map(|integration| {
            Some(seeddesk_asset_repositories::HostRepository {
                name: RepositoryName::parse(&integration.name).ok()?,
                checkout: integration.worktree.clone(),
                base: integration.base_oid.clone(),
            })
        })
        .collect()
}

pub(super) fn prepare_repository_worktrees(
    shared: &Shared,
    integrations: &[RepositoryIntegration],
) -> Result<()> {
    if integrations
        .iter()
        .all(|integration| integration.oid.is_none())
    {
        return Ok(());
    }
    let locations = repository_locations(shared)?;
    let _git_guard = shared
        .git_operation
        .lock()
        .map_err(|_| anyhow!("merge-manager Git lock was poisoned"))?;
    for integration in integrations {
        let Some(oid) = &integration.oid else {
            continue;
        };
        let (_, clone) = existing_repository_clone(locations, &integration.name)?;
        reset_repository_worktree(shared, &clone, &integration.worktree, oid)?;
    }
    Ok(())
}

pub(super) fn repository_worktrees_unchanged(
    integrations: &[RepositoryIntegration],
) -> Result<bool> {
    for integration in integrations {
        let Some(oid) = &integration.oid else {
            continue;
        };
        let head = git_stdout(&integration.worktree, ["rev-parse", "HEAD"])?;
        if &head != oid || !worktree_is_clean(&integration.worktree)? {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) fn integration_changed_paths(
    shared: &Shared,
    integrations: &[RepositoryIntegration],
) -> Result<Vec<String>> {
    let mut changed = Vec::new();
    if integrations
        .iter()
        .all(|integration| !integration.has_work())
    {
        return Ok(changed);
    }
    let locations = repository_locations(shared)?;
    for integration in integrations
        .iter()
        .filter(|integration| integration.has_work())
    {
        let Some(oid) = &integration.oid else {
            continue;
        };
        let (_, clone) = existing_repository_clone(locations, &integration.name)?;
        match classify_repository_range(
            &clone,
            &integration.name,
            integration.base_oid.as_deref(),
            oid,
            "combined integration candidate",
        )? {
            Eligibility::Eligible(paths) => changed.extend(paths),
            Eligibility::Ineligible(reason) => bail!("{reason}"),
        }
    }
    Ok(changed)
}

pub(super) fn validated_repository_work(state: &PersistentState) -> (bool, bool) {
    let mut work = false;
    let mut validated = true;
    for integration in &state.integration.repositories {
        if integration.has_work() {
            work = true;
            validated &= integration.validated_oid == integration.oid;
        }
    }
    (work, validated)
}

pub(super) fn mark_repositories_validated(
    state: &mut PersistentState,
    integrations: &[RepositoryIntegration],
) {
    for validated in integrations {
        if let Some(integration) = state
            .integration
            .repositories
            .iter_mut()
            .find(|integration| integration.name == validated.name)
        {
            if integration.oid == validated.oid {
                integration.validated_oid = integration.oid.clone();
            }
        }
    }
}

pub(super) fn invalidate_repository_validation(state: &mut PersistentState) {
    for integration in &mut state.integration.repositories {
        integration.validated_oid = None;
    }
}

/// Lands each validated repository with work by fast-forwarding its clone's branch under the
/// clone's maintenance lock, returning `NotNeeded` once SeedDesk's landing may follow. Each
/// repository's push waits until SeedDesk's own push holds `seeddesk_oid`.
pub(super) fn land_repositories(shared: &Shared, seeddesk_oid: &str) -> Result<LandingProgress> {
    let pending = shared
        .lock_state()?
        .persistent
        .integration
        .repositories
        .iter()
        .filter(|integration| integration.has_work())
        .cloned()
        .collect::<Vec<_>>();
    if pending.is_empty() {
        return Ok(LandingProgress::NotNeeded);
    }
    let locations = repository_locations(shared)?;
    for integration in pending {
        let Some(oid) = integration.oid.clone() else {
            continue;
        };
        let (name, clone) = existing_repository_clone(locations, &integration.name)?;
        if is_external_repository(locations, &integration.name) {
            shared.block(
                format!(
                    "{name} is configured as an external repository while the manager has work waiting to land there"
                ),
                format!(
                    "change {name} back to co-developed in Settings, or withdraw the proposals that work in {name}, then resume"
                ),
            )?;
            return Ok(LandingProgress::Halted);
        }
        let Some(_held) = lock::acquire(
            &lock::clone_lock(locations, &name),
            LockPurpose::CloneMaintenance,
            Wait::No,
        )
        .with_context(|| format!("take {name}'s clone maintenance lock"))?
        else {
            shared.record_event(ManagerEventKind::Waiting {
                reason: bounded(&format!(
                    "{name}'s clone is busy with other maintenance; landing waits for it{}",
                    lock::published_acquisition(&lock::clone_lock(locations, &name))
                        .map(|record| format!(" ({record})"))
                        .unwrap_or_default()
                )),
            })?;
            return Ok(LandingProgress::Halted);
        };
        let observed = observe_clone(&clone)?;
        if observed.branch != integration.branch {
            shared.block(
                format!(
                    "{name}'s clone switched from branch {} to {} while its work waited to land",
                    integration.branch, observed.branch
                ),
                format!(
                    "check out {} in {} again, or withdraw the proposals that work in {name}, then resume",
                    integration.branch,
                    clone.display()
                ),
            )?;
            return Ok(LandingProgress::Halted);
        }
        if observed.head != integration.base_oid {
            // The branch moved under the integration; taking that in comes
            // first, and is gated again.
            return Ok(LandingProgress::Progressed);
        }
        if !observed.clean {
            shared.record_event(ManagerEventKind::Waiting {
                reason: bounded(&format!(
                    "{name}'s clone {} holds uncommitted changes; its landing waits until it is clean",
                    clone.display()
                )),
            })?;
            return Ok(LandingProgress::Halted);
        }
        match ensure_repository_dependencies_approved(shared, &integration, seeddesk_oid)? {
            LandingProgress::NotNeeded => {}
            progress => return Ok(progress),
        }
        {
            let mut state = shared.lock_state()?;
            if !shared.admit_transaction_locked(&mut state)? {
                drop(state);
                shared.changed.notify_all();
                return Ok(LandingProgress::Halted);
            }
            let Some(recorded) = state
                .persistent
                .integration
                .repositories
                .iter_mut()
                .find(|recorded| recorded.name == integration.name)
            else {
                bail!("{name}'s integration disappeared while it was landing");
            };
            if recorded.oid.as_deref() != Some(oid.as_str()) {
                bail!("{name}'s integration changed while it was landing");
            }
            recorded.landing_oid = Some(oid.clone());
            state
                .persistent
                .repository_pushes_follow
                .insert(integration.name.clone(), seeddesk_oid.to_owned());
            shared.persist_locked(&state)?;
        }
        let output = {
            let _git_guard = shared
                .git_operation
                .lock()
                .map_err(|_| anyhow!("merge-manager Git lock was poisoned"))?;
            run_git(&clone, ["merge", "--ff-only", "--quiet", oid.as_str()])?
        };
        let landed = optional_commit(&clone, "HEAD")?;
        if landed.as_deref() != Some(oid.as_str()) {
            settle_repository_landing(shared, &integration.name, landed.as_deref())?;
            shared.record_event(ManagerEventKind::Waiting {
                reason: bounded(&format!(
                    "{name}'s branch could not be moved to its integration {oid}: {}; landing tries again",
                    summarize_git_output(&output)
                )),
            })?;
            return Ok(LandingProgress::Halted);
        }
        settle_repository_landing(shared, &integration.name, landed.as_deref())?;
        shared.record_event(ManagerEventKind::Diagnostic {
            message: format!("landed {oid} on {name}'s branch {}", integration.branch),
        })?;
    }
    shared.changed.notify_all();
    Ok(LandingProgress::NotNeeded)
}

/// Settles a repository landing from its clone's current `head`: marks it landed if at the landing
/// commit, not landed if still at the base, and otherwise leaves it for the branch's move to be
/// taken in.
fn settle_repository_landing(shared: &Shared, name: &str, head: Option<&str>) -> Result<()> {
    let mut state = shared.lock_state()?;
    let Some(integration) = state
        .persistent
        .integration
        .repositories
        .iter_mut()
        .find(|integration| integration.name == name)
    else {
        return Ok(());
    };
    let Some(landing) = integration.landing_oid.take() else {
        return Ok(());
    };
    if head == Some(landing.as_str()) {
        integration.base_oid = Some(landing.clone());
        integration.unpushed_oid = Some(landing);
        integration.push_failed_unix_ms = None;
    }
    shared.persist_locked(&state)
}

pub(super) fn repository_only_completion_ready(
    state: &PersistentState,
    canonical_oid: &str,
) -> bool {
    let integrated = state
        .proposals
        .iter()
        .filter(|proposal| matches!(proposal.status, ProposalStatus::Integrated { .. }))
        .collect::<Vec<_>>();
    !integrated.is_empty()
        && state.integration.oid.as_deref() == Some(canonical_oid)
        && state.canonical.integration_base_oid.as_deref() == Some(canonical_oid)
        && state.integration.validated_oid == state.integration.oid
        && state.pending_landing.is_none()
        && state.integration.pending_publication_oid.is_none()
        && state
            .integration
            .repositories
            .iter()
            .all(|repository| !repository.has_work() && repository.landing_oid.is_none())
        && integrated
            .iter()
            .flat_map(|proposal| &proposal.repositories)
            .all(|part| {
                state.integration.repositories.iter().any(|repository| {
                    repository.name == part.name
                        && repository.oid.is_some()
                        && repository.base_oid == repository.oid
                        && repository.validated_oid == repository.oid
                })
            })
}

/// Mark every integrated proposal landed when SeedDesk had nothing of its own
/// to land: the batch was its repositories' alone, and they have landed.
pub(super) fn finish_repository_landing(shared: &Shared, canonical_oid: &str) -> Result<bool> {
    let (proposal_changed, phase_changed) = {
        let mut state = shared.lock_state()?;
        if !repository_only_completion_ready(&state.persistent, canonical_oid) {
            return Ok(false);
        }
        let mut changed = Vec::new();
        for proposal in &mut state.persistent.proposals {
            if matches!(proposal.status, ProposalStatus::Integrated { .. }) {
                proposal.status = ProposalStatus::Landed {
                    canonical_oid: canonical_oid.to_owned(),
                };
                changed.push(proposal.proposal_id.clone());
            }
        }
        let phase_changed = shared.set_phase_locked(&mut state, ManagerPhase::Idle)?;
        let _ = clear_dependency_approval_locked(shared, &mut state)?;
        let proposal_changed = !changed.is_empty();
        for proposal_id in changed {
            shared.record_event_locked(
                &mut state,
                ManagerEventKind::ProposalStatusChanged {
                    proposal_id,
                    status: ProposalStatus::Landed {
                        canonical_oid: canonical_oid.to_owned(),
                    },
                },
            )?;
        }
        (proposal_changed, phase_changed)
    };
    if proposal_changed || phase_changed {
        shared.changed.notify_all();
    }
    Ok(proposal_changed || phase_changed)
}

/// Builds a non-interactive remote Git command using the user's config, credential helpers, and SSH
/// agent like the guardian's clone keeper. Asset repository remotes must instead go through
/// [`repository_network_git`] to enforce allowed transports.
pub(super) fn network_git(ceiling: &Path, clone: &Path) -> Command {
    let mut command = Command::new(GIT_PATH);
    configure_parent_death(&mut command);
    for variable in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_NAMESPACE",
    ] {
        command.env_remove(variable);
    }
    command
        .arg("-c")
        .arg("core.hooksPath=/dev/null")
        .arg("-C")
        .arg(clone)
        .current_dir(clone)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "")
        .env("SSH_ASKPASS_REQUIRE", "never")
        .env("GIT_CEILING_DIRECTORIES", ceiling)
        .env("LC_ALL", "C")
        .stdin(Stdio::null());
    command
}

/// Runs push/fetch in `clone` via [`repository_network_git`]. When a server redirect causes Git to
/// refuse, the error ends with the redirect target URL so the person can re-add the repository
/// there.
fn run_network_git(locations: &Locations, clone: &Path, arguments: &[&str]) -> Result<GitOutput> {
    let trace = remote::Trace::create().ok();
    let mut command =
        repository_network_git(locations, clone, trace.as_ref().map(remote::Trace::path))?;
    command.args(arguments);
    let output = run_bounded_command(
        &mut command,
        NETWORK_GIT_TIMEOUT,
        MAX_GIT_OUTPUT_BYTES,
        &format!("Git in {}", clone.display()),
    )?;
    let mut stderr = output.stderr;
    if !output.status.success() {
        let address = origin_addresses(clone)
            .and_then(|keys| keys.into_iter().find_map(|(_, mut values)| values.pop()))
            .unwrap_or_default();
        if let Some(target) = trace.and_then(|trace| trace.redirect(&address)) {
            // First, so the bound on Git's output never cuts it.
            let mut explained = remote::redirect_message(&target).into_bytes();
            explained.push(b'\n');
            explained.extend_from_slice(&stderr);
            stderr = explained;
        }
    }
    Ok(GitOutput {
        status: output.status,
        stdout: redacted_output(&output.stdout),
        stderr: redacted_output(&stderr),
    })
}

/// Redact before bounding output so truncation never splits a credential URL and bypasses
/// redaction.
pub(super) fn redacted_output(bytes: &[u8]) -> String {
    bounded_output(credentials::redact(&String::from_utf8_lossy(bytes)).as_bytes())
}

/// Refuse embedded credentials in origin URLs because Git passes them on the command line to user
/// credential helpers.
pub(super) fn repository_network_git(
    locations: &Locations,
    clone: &Path,
    trace: Option<&Path>,
) -> Result<Command> {
    // Exactly the keys the Mutator refuses a sign-in in: origin's fetch and
    // push addresses in the clone's own configuration.
    let addresses = origin_addresses(clone);
    if let Some(refusal) = addresses
        .iter()
        .flatten()
        .flat_map(|(_, values)| values)
        .find_map(|address| remote::check_address(address).err())
    {
        bail!(
            "SeedDesk does not push to or fetch from this repository, because its address in SeedDesk's copy is not one SeedDesk reaches a repository at. {refusal} To use another address, remove the repository on the Asset Repositories page and add it again."
        );
    }
    ensure!(
        addresses.is_some_and(|keys| {
            keys.iter()
                .flat_map(|(_, values)| values)
                .all(|address| !credentials::holds_signin(address))
        }),
        "SeedDesk does not push to or fetch from this repository, because its address in SeedDesk's copy holds a sign-in. To use it, remove the repository on the Asset Repositories page and add it again: SeedDesk then keeps the sign-in apart, in its private sign-in file."
    );
    let mut command = network_git(locations.store(), clone);
    let name = clone
        .file_name()
        .and_then(|leaf| leaf.to_str())
        .and_then(|leaf| RepositoryName::parse(leaf).ok());
    let helper = match name {
        Some(_) => {
            Some(std::env::current_exe().context("find the merge manager's own executable")?)
        }
        None => None,
    };
    command.envs(remote::git_environment(
        locations,
        name.as_ref().zip(helper.as_deref()),
        trace,
    ));
    Ok(command)
}

/// Reads all `remote.origin.url` and `remote.origin.pushurl` values from `clone`'s config without
/// the diagnostic bound so no value hides past truncation; returns `None` if any answer cannot be
/// read whole.
fn origin_addresses(clone: &Path) -> Option<Vec<(&'static str, Vec<String>)>> {
    ["remote.origin.url", "remote.origin.pushurl"]
        .into_iter()
        .map(|key| {
            let mut command = sanitized_git_command();
            command
                .args(["config", "--local", "--get-all", key])
                .current_dir(clone)
                .stdin(Stdio::null());
            let output = run_bounded_command(
                &mut command,
                GIT_TIMEOUT,
                MAX_GIT_OUTPUT_BYTES,
                &format!("Git in {}", clone.display()),
            )
            .ok()?;
            // Git answers 1 for a key that is not set.
            if output.status.code() == Some(1) {
                return Some((key, Vec::new()));
            }
            if !output.status.success() {
                return None;
            }
            let values = String::from_utf8_lossy(&output.stdout)
                .lines()
                .map(str::to_owned)
                .collect();
            Some((key, values))
        })
        .collect()
}

fn report_push(
    locations: &Locations,
    name: &RepositoryName,
    failed: bool,
    message: &str,
    detail: Option<&str>,
) {
    let result = status::update(locations, |status| {
        if let Some(repository) = status.repositories.get_mut(name) {
            repository.report(landing::PUSH_REPORT, failed, message, detail, unix_millis());
        }
    });
    if let Err(error) = result {
        eprintln!("merge-manager could not write {name}'s push report: {error}");
    }
}

/// Returns whether `name`'s landed work still waits for SeedDesk's push to hold or fail on its
/// paired commit (while still landing/landed), returning false when `seeddesk_pushes` is off so it
/// never waits forever. `seeddesk_push` caches the push record.
fn awaits_seeddesk_push(
    shared: &Shared,
    name: &str,
    seeddesk_pushes: bool,
    seeddesk_push: &mut Option<canonical_push::PushState>,
) -> Result<bool> {
    if !seeddesk_pushes {
        return Ok(false);
    }
    let (required, branch, integration_oid) = {
        let state = shared.lock_state()?;
        let Some(required) = state.persistent.repository_pushes_follow.get(name).cloned() else {
            return Ok(false);
        };
        (
            required,
            state.persistent.canonical.branch.clone(),
            state.persistent.integration.oid.clone(),
        )
    };
    let root = &shared.paths.repository_root;
    if optional_commit(root, &required)?.is_none() {
        return Ok(false);
    }
    let push = match seeddesk_push {
        Some(push) => push,
        None => seeddesk_push.insert(canonical_push::PushState::load(shared)?),
    };
    if push.releases(root, &required)? {
        return Ok(false);
    }
    let canonical_tip = match branch {
        Some(branch) => optional_commit(root, &format!("refs/heads/{branch}"))?,
        None => None,
    };
    Ok(contains(root, canonical_tip.as_deref(), Some(&required))?
        || contains(root, integration_oid.as_deref(), Some(&required))?)
}

/// Pushes unpushed landed commits immediately and retries after [`PUSH_RETRY_INTERVAL`] while
/// **Push landed work to origin** is on. While off, nothing is pushed and integrations retire
/// ([`retire_idle_repository_integrations`]); the next landing after re-enabling pushes all prior
/// landed commits.
pub(super) fn push_landed_repositories(shared: &Shared) -> Result<()> {
    push_landed_repositories_with(shared, run_network_git, unix_millis)
}

pub(super) fn push_landed_repositories_with(
    shared: &Shared,
    mut run: impl FnMut(&Locations, &Path, &[&str]) -> Result<GitOutput>,
    mut clock: impl FnMut() -> u64,
) -> Result<()> {
    if !seeddesk_workflow::origin_push::pushes_landed_work(&shared.paths.shared_state_directory) {
        return Ok(());
    }
    let now = clock();
    let due = shared
        .lock_state()?
        .persistent
        .integration
        .repositories
        .iter()
        .filter(|integration| integration.unpushed_oid.is_some())
        .filter(|integration| {
            integration.push_failed_unix_ms.is_none_or(|failed| {
                now.saturating_sub(failed)
                    >= u64::try_from(PUSH_RETRY_INTERVAL.as_millis()).unwrap_or(u64::MAX)
            })
        })
        .cloned()
        .collect::<Vec<_>>();
    if due.is_empty() {
        return Ok(());
    }
    let locations = repository_locations(shared)?;
    let seeddesk_pushes = canonical_push::seeddesk_push(shared) == canonical_push::SeedDeskPush::On;
    let mut seeddesk_push = None;
    for integration in due {
        let Some(unpushed) = integration.unpushed_oid.clone() else {
            continue;
        };
        if is_external_repository(locations, &integration.name) {
            continue;
        }
        if awaits_seeddesk_push(
            shared,
            &integration.name,
            seeddesk_pushes,
            &mut seeddesk_push,
        )? {
            continue;
        }
        let (name, clone) = existing_repository_clone(locations, &integration.name)?;
        let Some(_held) = lock::acquire(
            &lock::clone_lock(locations, &name),
            LockPurpose::CloneMaintenance,
            Wait::No,
        )
        .with_context(|| format!("take {name}'s clone maintenance lock"))?
        else {
            continue;
        };
        let tip = (|| -> Result<String> {
            let tip = optional_commit(&clone, &format!("refs/heads/{}", integration.branch))?;
            ensure!(
                contains(&clone, tip.as_deref(), Some(&unpushed))?,
                "{name}: the landed commit {} was not pushed, because branch {} in SeedDesk's copy of the repository no longer contains it. SeedDesk keeps it and tries again; put {} back on {} and the next attempt pushes it.",
                &unpushed[..unpushed.len().min(12)], integration.branch, &unpushed[..unpushed.len().min(12)], integration.branch
            );
            tip.ok_or_else(|| anyhow!("{name}'s branch is missing"))
        })();
        let precondition_failed = tip.is_err();
        let output = match &tip {
            Ok(tip) => {
                let refspec = format!("{tip}:refs/heads/{}", integration.branch);
                run(
                    locations,
                    &clone,
                    &["push", "--porcelain", "--quiet", landing::REMOTE, &refspec],
                )
            }
            Err(error) => Err(anyhow!("{error:#}")),
        };
        if output.as_ref().is_ok_and(|output| output.status.success()) {
            let updated = {
                let mut state = shared.lock_state()?;
                let mut updated = false;
                if let Some(recorded) = state
                    .persistent
                    .integration
                    .repositories
                    .iter_mut()
                    .find(|recorded| recorded.name == integration.name)
                {
                    if recorded.unpushed_oid.as_deref() == Some(unpushed.as_str()) {
                        recorded.unpushed_oid = None;
                        recorded.push_failed_unix_ms = None;
                        updated = true;
                    }
                }
                if updated {
                    state
                        .persistent
                        .repository_pushes_follow
                        .remove(&integration.name);
                    shared.persist_locked(&state)?;
                }
                updated
            };
            if !updated {
                continue;
            }
            report_push(
                locations,
                &name,
                false,
                "SeedDesk pushed the work it landed here.",
                None,
            );
            shared.record_event(ManagerEventKind::Diagnostic {
                message: format!(
                    "pushed {name}'s branch {} at {}",
                    integration.branch,
                    tip.as_ref().expect("successful push has a tip")
                ),
            })?;
            continue;
        }
        let updated = {
            let mut state = shared.lock_state()?;
            let mut updated = false;
            if let Some(recorded) = state
                .persistent
                .integration
                .repositories
                .iter_mut()
                .find(|recorded| recorded.name == integration.name)
            {
                if recorded.unpushed_oid.as_deref() == Some(unpushed.as_str()) {
                    recorded.push_failed_unix_ms = Some(clock());
                    updated = true;
                }
            }
            if updated {
                shared.persist_locked(&state)?;
            }
            updated
        };
        if !updated {
            continue;
        }
        let detail = match output {
            Ok(output) => summarize_git_output(&output),
            Err(error) => bounded(&format!("{error:#}")),
        };
        report_push(
            locations,
            &name,
            true,
            "SeedDesk landed work here but could not push it. Nothing is lost: it tries again in ten minutes and after the next landing, and merges in whatever the repository gained meanwhile.",
            Some(&detail),
        );
        shared.record_event(ManagerEventKind::Diagnostic {
            message: bounded(&format!(
                "pushing {name}'s branch {} failed; it is tried again later: {detail}",
                integration.branch
            )),
        })?;
        if precondition_failed {
            continue;
        }
        // A refused push usually means the remote gained commits; fetching
        // brings them to where the next pass merges them in.
        let fetched = run(
            locations,
            &clone,
            &["fetch", "--quiet", "--prune", landing::REMOTE],
        );
        let failure = match fetched {
            Ok(output) if output.status.success() => None,
            Ok(output) => Some(summarize_git_output(&output)),
            Err(error) => Some(bounded(&format!("{error:#}"))),
        };
        if let Some(detail) = failure {
            shared.record_event(ManagerEventKind::Diagnostic {
                message: bounded(&format!(
                    "{name} could not be fetched after its push failed: {detail}"
                )),
            })?;
        }
    }
    Ok(())
}

pub(super) fn settle_interrupted_repository_landings(shared: &Shared) -> Result<()> {
    let interrupted = shared
        .lock_state()?
        .persistent
        .integration
        .repositories
        .iter()
        .filter(|integration| integration.landing_oid.is_some())
        .map(|integration| integration.name.clone())
        .collect::<Vec<_>>();
    if interrupted.is_empty() {
        return Ok(());
    }
    let locations = repository_locations(shared)?;
    for name in interrupted {
        let (_, clone) = existing_repository_clone(locations, &name)?;
        let head = optional_commit(&clone, "HEAD")?;
        settle_repository_landing(shared, &name, head.as_deref())?;
    }
    Ok(())
}

pub(super) fn repository_in_use(state: &PersistentState, name: &str) -> bool {
    state.proposals.iter().any(|proposal| {
        proposal.repositories.iter().any(|part| part.name == name)
            && !matches!(
                proposal.status,
                ProposalStatus::Landed { .. }
                    | ProposalStatus::Withdrawn
                    | ProposalStatus::Blocked { .. }
                    | ProposalStatus::AwaitingApproval
            )
    }) || state.repairs.iter().any(|repair| {
        repair.repositories.iter().any(|part| part.name == name)
            && (matches!(
                repair.status,
                RepairStatus::AwaitingEdits
                    | RepairStatus::AwaitingApproval
                    | RepairStatus::AwaitingDecision
            ) || repair.awaits_its_gate(&state.integration)
                || (repair.status == RepairStatus::Approved
                    && (approval_repair_phase_matches(&state.phase, repair)
                        || matches!(
                            &state.phase,
                            ManagerPhase::RepairingInChat { operation_id, .. }
                            if operation_id == &repair.operation_id
                        )
                        || matches!(
                            &state.phase,
                            ManagerPhase::AwaitingUnexpectedRepairDecision { operation_id, repaired_oid, .. }
                            if operation_id == &repair.operation_id
                                && Some(repaired_oid.as_str()) == repair.resulting_oid.as_deref()
                        ))))
    })
}

/// Retires idle integrations (removing their worktree, published commit, and landing hold) once
/// nothing remains to land, push, or use them. When **Push landed work to origin** is off, landed
/// work counts as nothing left to push.
pub(super) fn retire_idle_repository_integrations(shared: &Shared) -> Result<()> {
    let pushes =
        seeddesk_workflow::origin_push::pushes_landed_work(&shared.paths.shared_state_directory);
    let idle = {
        let state = shared.lock_state()?;
        state
            .persistent
            .integration
            .repositories
            .iter()
            .filter(|integration| {
                !integration.has_work()
                    && (integration.unpushed_oid.is_none() || !pushes)
                    && integration.landing_oid.is_none()
                    && !repository_in_use(&state.persistent, &integration.name)
            })
            .cloned()
            .collect::<Vec<_>>()
    };
    if idle.is_empty() {
        return Ok(());
    }
    let locations = repository_locations(shared)?;
    for integration in idle {
        {
            let mut state = shared.lock_state()?;
            state
                .persistent
                .integration
                .repositories
                .retain(|recorded| recorded.name != integration.name);
            state
                .persistent
                .repository_pushes_follow
                .remove(&integration.name);
            shared.persist_locked(&state)?;
        }
        let Ok((name, clone)) = repository_clone(locations, &integration.name) else {
            continue;
        };
        if fs::symlink_metadata(clone.join(".git")).is_ok() {
            let _git_guard = shared
                .git_operation
                .lock()
                .map_err(|_| anyhow!("merge-manager Git lock was poisoned"))?;
            remove_repository_worktree(&clone, &integration.worktree);
            let _ = run_git(&clone, ["update-ref", "-d", integration.reference.as_str()]);
            prune_repository_proposal_references(shared, &clone, &integration.name)?;
        }
        release_landing_hold(shared, locations, &name);
    }
    Ok(())
}

fn prune_repository_proposal_references(shared: &Shared, clone: &Path, name: &str) -> Result<()> {
    let prefix = landing::proposal_reference_prefix(&repository_key(shared));
    let listed = git_stdout(
        clone,
        ["for-each-ref", "--format=%(refname)", prefix.as_str()],
    )?;
    let needed = {
        let state = shared.lock_state()?;
        let mut needed = std::collections::BTreeSet::new();
        for proposal in &state.persistent.proposals {
            if proposal_requires_retained_commit(&proposal.status)
                || matches!(proposal.status, ProposalStatus::Integrated { .. })
            {
                for part in &proposal.repositories {
                    if part.name == name {
                        needed.insert(part.commit_oid.clone());
                    }
                }
            }
        }
        for repair in &state.persistent.repairs {
            for part in &repair.repositories {
                if part.name == name {
                    needed.extend(part.resulting_oid.clone());
                }
            }
        }
        needed
    };
    for reference in listed.lines() {
        let oid = reference.trim_start_matches(&prefix);
        if !needed.contains(oid) {
            let _ = run_git(clone, ["update-ref", "-d", reference]);
        }
    }
    Ok(())
}

/// Runs pre-reconciliation maintenance: settles interrupted landings, pushes landed work, and
/// retires idle integrations. An unreachable repository is reported and retried next pass without
/// ever stopping SeedDesk's own work.
pub(super) fn maintain_repositories(shared: &Shared) -> Result<()> {
    if shared.paths.asset_repositories.is_none() {
        return Ok(());
    }
    for (step, label) in [
        (
            settle_interrupted_repository_landings as fn(&Shared) -> Result<()>,
            "settle an interrupted asset repository landing",
        ),
        (
            push_landed_repositories,
            "push landed asset repository work",
        ),
        (
            retire_idle_repository_integrations,
            "retire finished asset repository integrations",
        ),
        (
            release_stray_landing_holds,
            "release landing holds no integration needs",
        ),
    ] {
        if let Err(error) = step(shared) {
            shared.record_event(ManagerEventKind::Waiting {
                reason: bounded(&format!(
                    "could not {label}: {error:#}; retrying automatically"
                )),
            })?;
        }
    }
    Ok(())
}

struct IncomingRepositoryWork {
    name: String,
    clone: PathBuf,
    integration: RepositoryIntegration,
    incoming: String,
    /// Where the clone's branch stands once this is taken in: the integration's
    /// new base when the branch itself moved.
    new_base: Option<Option<String>>,
}

/// Takes in commits each repository's clone branch or remote gained elsewhere (one merge per pass,
/// gated before landing like canonical updates), handing conflicts to a repair chat.
pub(super) fn synchronize_repositories(
    shared: &Shared,
) -> Result<CanonicalSynchronizationProgress> {
    let Some(locations) = shared.paths.asset_repositories.as_ref() else {
        return Ok(CanonicalSynchronizationProgress::NotNeeded);
    };
    let recorded = shared
        .lock_state()?
        .persistent
        .integration
        .repositories
        .clone();
    let configuration = configuration::read(locations).ok();
    let mut names = configuration
        .as_ref()
        .map(|configuration| {
            configuration
                .repositories
                .iter()
                .filter(|entry| entry.trust.is_co_dev())
                .map(|entry| entry.name.to_string())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    for integration in &recorded {
        let external = configuration.as_ref().is_some_and(|configuration| {
            configuration
                .repositories
                .iter()
                .any(|entry| entry.name.as_str() == integration.name && entry.trust.is_external())
        });
        if !external && !names.contains(&integration.name) {
            names.push(integration.name.clone());
        }
    }
    for name in names {
        let incoming = match incoming_repository_work(shared, locations, &recorded, &name) {
            Ok(Incoming::Work(incoming)) => *incoming,
            Ok(Incoming::Nothing) => continue,
            Ok(Incoming::Blocked) => return Ok(CanonicalSynchronizationProgress::Halted),
            Err(error) => {
                eprintln!("merge-manager could not read asset repository {name}: {error:#}");
                continue;
            }
        };
        return take_in_repository_work(shared, locations, incoming);
    }
    Ok(CanonicalSynchronizationProgress::NotNeeded)
}

enum Incoming {
    Nothing,
    Work(Box<IncomingRepositoryWork>),
    Blocked,
}

fn incoming_repository_work(
    shared: &Shared,
    locations: &Locations,
    recorded: &[RepositoryIntegration],
    name: &str,
) -> Result<Incoming> {
    let (_, clone) = repository_clone(locations, name)?;
    if fs::symlink_metadata(clone.join(".git")).is_err() {
        return Ok(Incoming::Nothing);
    }
    let clone = canonical_existing(&clone)?;
    let observed = observe_clone(&clone)?;
    let existing = recorded.iter().find(|integration| integration.name == name);
    if let Some(integration) = existing {
        if integration.landing_oid.is_some() {
            return Ok(Incoming::Nothing);
        }
        if integration.branch != observed.branch {
            shared.block(
                format!(
                    "{name}'s clone switched from branch {} to {} while the manager integrates work there",
                    integration.branch, observed.branch
                ),
                format!(
                    "check out {} in {} again, or withdraw the proposals that work in {name}, then resume",
                    integration.branch,
                    clone.display()
                ),
            )?;
            return Ok(Incoming::Blocked);
        }
        // The branch moved from elsewhere: another SeedDesk's landing, or the
        // person's own commit.
        if observed.head != integration.base_oid {
            let Some(head) = observed.head.as_ref() else {
                shared.block(
                    format!(
                        "{name}'s branch {} has no commit while the manager integrates work there",
                        integration.branch
                    ),
                    "restore the branch in the repository's clone, or withdraw the proposals that work there, then resume",
                )?;
                return Ok(Incoming::Blocked);
            };
            if !contains(&clone, Some(head), integration.base_oid.as_deref())? {
                shared.block(
                    format!(
                        "{name}'s branch {} no longer contains {}, where the manager's integration of it starts",
                        integration.branch,
                        integration.base_oid.as_deref().unwrap_or("its first commit")
                    ),
                    "restore the branch in the repository's clone, or withdraw the proposals that work there, then resume",
                )?;
                return Ok(Incoming::Blocked);
            }
            return Ok(Incoming::Work(Box::new(IncomingRepositoryWork {
                name: name.to_owned(),
                clone,
                integration: integration.clone(),
                incoming: head.clone(),
                new_base: Some(observed.head.clone()),
            })));
        }
    }
    let Some(upstream) = observed.upstream.clone() else {
        return Ok(Incoming::Nothing);
    };
    if contains(&clone, observed.head.as_deref(), Some(&upstream))? {
        return Ok(Incoming::Nothing);
    }
    let integration = match existing {
        Some(existing) => {
            if contains(&clone, existing.oid.as_deref(), Some(&upstream))? {
                return Ok(Incoming::Nothing);
            }
            existing.clone()
        }
        None => {
            if !observed.clean {
                return Ok(Incoming::Nothing);
            }
            new_repository_integration(shared, name, &observed)
        }
    };
    Ok(Incoming::Work(Box::new(IncomingRepositoryWork {
        name: name.to_owned(),
        clone,
        integration,
        incoming: upstream,
        new_base: None,
    })))
}

fn take_in_repository_work(
    shared: &Shared,
    locations: &Locations,
    work: IncomingRepositoryWork,
) -> Result<CanonicalSynchronizationProgress> {
    let IncomingRepositoryWork {
        name,
        clone,
        mut integration,
        incoming,
        new_base,
    } = work;
    let (parsed, _) = repository_clone(locations, &name)?;
    if !shared
        .lock_state()?
        .persistent
        .integration
        .repositories
        .iter()
        .any(|recorded| recorded.name == name)
    {
        hold_for_landing(shared, locations, &parsed)?;
    }
    let outcome = {
        let _git_guard = shared
            .git_operation
            .lock()
            .map_err(|_| anyhow!("merge-manager Git lock was poisoned"))?;
        if integration.oid.is_some()
            && contains(&clone, Some(&incoming), integration.oid.as_deref())?
        {
            // The branch or the remote already holds the whole integration.
            RepositoryMerge::Merged(incoming.clone())
        } else {
            merge_into_repository_integration(
                shared,
                &clone,
                &integration,
                &incoming,
                MergeCommitSource::Upstream,
            )?
        }
    };
    match outcome {
        RepositoryMerge::Conflict => {
            let before_oid = integration.oid.clone();
            {
                let mut state = shared.lock_state()?;
                store_repository_integration(&mut state.persistent, integration);
                shared.persist_locked(&state)?;
            }
            register_repository_conflict(shared, &name, before_oid, &incoming)?;
            return Ok(CanonicalSynchronizationProgress::Progressed);
        }
        RepositoryMerge::Merged(oid) => integration.oid = Some(oid),
        RepositoryMerge::AlreadyContained => {}
    }
    if let Some(base) = new_base {
        integration.base_oid = base;
    }
    publish_repository_integration(&clone, &integration)?;
    let resulting = integration.oid.clone();
    {
        let mut state = shared.lock_state()?;
        store_repository_integration(&mut state.persistent, integration);
        invalidate_integration_validation(&mut state.persistent);
        reset_validation_failures(&mut state.persistent);
        clear_dependency_approval_locked(shared, &mut state)?;
        shared.persist_locked(&state)?;
    }
    shared.record_event(ManagerEventKind::Diagnostic {
        message: format!(
            "took {incoming} into {name}'s integration, now {}",
            resulting.as_deref().unwrap_or("empty")
        ),
    })?;
    shared.changed.notify_all();
    Ok(CanonicalSynchronizationProgress::Progressed)
}

/// Hands a conflict between a repository's `before_oid` and `incoming` to a repair chat in that
/// repository's worktree; SeedDesk's own integration takes no part and stays unchanged as the
/// chat's starting point.
fn register_repository_conflict(
    shared: &Shared,
    name: &str,
    before_oid: Option<String>,
    incoming: &str,
) -> Result<()> {
    let operation_id = Uuid::new_v4().to_string();
    let capacity = current_repair_capacity(shared)?;
    let enabled = enabled_providers(shared)?;
    shared.record_event(ManagerEventKind::GitOperationStarted {
        operation_id: operation_id.clone(),
        operation: GitOperationKind::MergeRepository,
        before_oid: before_oid.clone().unwrap_or_default(),
        target_oid: incoming.to_owned(),
    })?;
    {
        let mut state = shared.lock_state()?;
        let seeddesk_oid = state
            .persistent
            .integration
            .oid
            .clone()
            .ok_or_else(|| anyhow!("integration OID is missing"))?;
        // The conflicting repository comes first, with what it merges in;
        // every other repository holding integrated work follows, so the
        // chat starts on that work wherever it has to change an app too.
        let mut repositories = vec![RepairRepository {
            name: name.to_owned(),
            before_oid,
            target_oid: Some(incoming.to_owned()),
            resulting_oid: None,
        }];
        repositories.extend(
            integrated_repair_repositories(&state.persistent)
                .into_iter()
                .filter(|part| part.name != name),
        );
        let protected = state.persistent.stable_repair_authorization.clone();
        make_repair_room(
            &shared.paths.archive_path,
            &mut state.persistent.repairs,
            protected.as_deref(),
        )?;
        // The repair belongs to no proposal, so it starts in the picker's top
        // enabled row. With nothing that can run it waits, and the launch
        // check after the wait moves it to a model that can.
        let (model, wait) = match choose_repair_model(
            shared.pick_repair_model,
            &capacity,
            &enabled,
            None,
            &[],
            &[],
        ) {
            RepairModelOutcome::Model(model) => (model, None),
            RepairModelOutcome::Wait(wait) => (RepairModel::PICKER[0], Some(wait)),
        };
        state.persistent.repairs.push(RepairRecord {
            operation_id: operation_id.clone(),
            operation: GitOperationKind::MergeRepository,
            proposal_id: None,
            backend: model
                .recorded_backend()
                .ok_or_else(|| anyhow!("the repository repair model has no backend"))?,
            model,
            exhausted_terminal_models: Vec::new(),
            unknown_usage_terminal_failures: Vec::new(),
            clean_validation_retry: false,
            before_oid: seeddesk_oid.clone(),
            target_oid: seeddesk_oid,
            resulting_oid: None,
            status: RepairStatus::AwaitingEdits,
            attempt: 0,
            returned_results: 0,
            failure: None,
            created_unix_ms: unix_millis(),
            repair_chat: None,
            instruction_id: None,
            notice: None,
            repositories,
        });
        match wait {
            Some(wait) => set_repair_capacity_wait_locked(shared, &mut state, &operation_id, wait)?,
            None => {
                set_repair_chat_phase_locked(shared, &mut state, &operation_id)?;
            }
        }
    }
    shared.changed.notify_all();
    Ok(())
}

/// Returns repair entries for all repositories with an integration commit so the repair chat works
/// on and preserves integrated work; other repositories join once the chat opens a worktree there
/// ([`repair_part_joining`]).
pub(super) fn integrated_repair_repositories(state: &PersistentState) -> Vec<RepairRepository> {
    state
        .integration
        .repositories
        .iter()
        .filter(|integration| integration.oid.is_some())
        .map(|integration| RepairRepository {
            name: integration.name.clone(),
            before_oid: integration.oid.clone(),
            target_oid: None,
            resulting_oid: None,
        })
        .collect()
}

/// Creates a repair entry when a chat opens a worktree in an un-named repository (needed for
/// cross-repo changes like shared dependency locks), starting at its integration commit or clone
/// branch head for the chat to build on.
pub(super) fn repair_part_joining(shared: &Shared, name: &str) -> Result<RepairRepository> {
    let locations = repository_locations(shared)?;
    let entry = configuration::read(locations)
        .ok()
        .and_then(|configuration| {
            configuration
                .repositories
                .into_iter()
                .find(|entry| entry.name.as_str() == name)
        })
        .ok_or_else(|| {
            anyhow!(
                "{name} is not one of the asset repositories set up on this computer, so the \
                 Merge Manager cannot take work there into its repair"
            )
        })?;
    ensure!(
        entry.trust.is_co_dev(),
        "{name} is an external asset repository, whose work the Merge Manager never \
         integrates, so nothing committed there can be part of its repair"
    );
    let (_, clone) = existing_repository_clone(locations, name)?;
    let integrated = repository_integration(&shared.lock_state()?.persistent, name)
        .map(|integration| integration.oid.clone());
    let before_oid = match integrated {
        Some(oid) => oid,
        None => observe_clone(&clone)?.head,
    };
    Ok(RepairRepository {
        name: name.to_owned(),
        before_oid,
        target_oid: None,
        resulting_oid: None,
    })
}

/// Rejects handed-back commits in a repository the repair does not name because its worktree was
/// never registered and would be silently dropped; a worktree opened and left at the repair's start
/// changes nothing.
pub(super) fn unregistered_repair_work(
    shared: &Shared,
    repair: &RepairRecord,
    expected: &[RepositoryCommit],
) -> Result<Option<String>> {
    for commit in expected {
        if repair
            .repositories
            .iter()
            .any(|part| part.name == commit.name)
        {
            continue;
        }
        let part = match repair_part_joining(shared, &commit.name) {
            Ok(part) => part,
            Err(error) => {
                let unchanged = repository_locations(shared)
                    .ok()
                    .and_then(|locations| existing_repository_clone(locations, &commit.name).ok())
                    .and_then(|(_, clone)| optional_commit(&clone, "HEAD").ok().flatten())
                    .is_some_and(|head| head == commit.oid);
                if unchanged {
                    continue;
                }
                return Ok(Some(format!(
                    "this chat's commit {} in {} cannot be part of the repair: {error:#}",
                    commit.oid, commit.name
                )));
            }
        };
        if part.before_oid.as_deref() == Some(commit.oid.as_str()) {
            continue;
        }
        let start = part.before_oid.as_deref().unwrap_or("its first commit");
        return Ok(Some(format!(
            "this chat's commit {} in {name} is not part of the repair yet, because the Merge \
             Manager has not taken this chat's worktree in {name} into it. That worktree must \
             build on {start}, where the repair starts in {name}: merge {start} into it if it \
             does not, then run `make check` again. The Mutator adds the worktree to the repair \
             as soon as it builds on that commit",
            commit.oid,
            name = commit.name,
        )));
    }
    Ok(None)
}

pub(super) struct RepairChatRepositories {
    /// Each repository's handed-back commit, in the repair's order.
    pub(super) results: Vec<RepairRepository>,
    pub(super) changed_paths: Vec<String>,
}

/// Checks each named repository worktree in `repair`: clean, at the handed-back commit, descending
/// from the repair's start, and containing any merged target. Actionable chat errors return as
/// `Ok(Err(..))`.
pub(super) fn repair_chat_repositories(
    shared: &Shared,
    repair: &RepairRecord,
    binding: &RepairChatBinding,
    expected: &[RepositoryCommit],
) -> Result<std::result::Result<RepairChatRepositories, String>> {
    let mut checked = RepairChatRepositories {
        results: Vec::new(),
        changed_paths: Vec::new(),
    };
    if repair.repositories.is_empty() {
        return Ok(Ok(checked));
    }
    let locations = repository_locations(shared)?;
    for part in &repair.repositories {
        let Some(worktree) = binding
            .repositories
            .iter()
            .find(|worktree| worktree.name == part.name)
        else {
            return Ok(Err(format!(
                "this chat has no worktree in {} registered for the repair; open one there at {}",
                part.name,
                part.before_oid.as_deref().unwrap_or("its first commit")
            )));
        };
        let Some(expected) = expected.iter().find(|commit| commit.name == part.name) else {
            return Ok(Err(format!(
                "the handed-back result names no commit in {}",
                part.name
            )));
        };
        let (_, clone) = existing_repository_clone(locations, &part.name)?;
        let path = canonical_existing(&worktree.worktree)?;
        let Ok(tree) = open_clone_worktree(&path, &clone) else {
            return Ok(Err(format!(
                "{} is no longer a worktree of {}'s clone",
                path.display(),
                part.name
            )));
        };
        if let Some(operation) = agent_git_operation(&tree)? {
            return Ok(Err(format!(
                "this chat is still in the middle of a Git {operation} in {}",
                part.name
            )));
        }
        if !agent_worktree_is_clean(&tree)? {
            return Ok(Err(format!(
                "this chat's worktree in {} holds uncommitted changes",
                part.name
            )));
        }
        let head = agent_head(&tree)?;
        if head != expected.oid {
            return Ok(Err(format!(
                "this chat's worktree in {} is at {head}, not the handed-back commit {}",
                part.name, expected.oid
            )));
        }
        if !contains(&clone, Some(&head), part.before_oid.as_deref())? {
            return Ok(Err(format!(
                "commit {head} in {} does not descend from the repair's start there, {}; build on it instead of replacing it",
                part.name,
                part.before_oid.as_deref().unwrap_or("its first commit")
            )));
        }
        if let Some(target) = &part.target_oid {
            if !is_ancestor(&clone, target, &head)? {
                return Ok(Err(format!(
                    "commit {head} in {} does not contain {target}; merge it there and resolve the conflicts",
                    part.name
                )));
            }
        }
        if Some(head.as_str()) != part.before_oid.as_deref() {
            match classify_repository_range(
                &clone,
                &part.name,
                part.before_oid.as_deref(),
                &head,
                "repair chat result",
            )? {
                Eligibility::Eligible(paths) => checked.changed_paths.extend(paths),
                Eligibility::Ineligible(reason) => return Ok(Err(reason)),
            }
        }
        checked.results.push(RepairRepository {
            resulting_oid: Some(head),
            ..part.clone()
        });
    }
    Ok(Ok(checked))
}

/// Root each handed-back repository commit and record it on the repair, so
/// approving the repair takes it into the integration.
pub(super) fn record_repair_repository_results(
    shared: &Shared,
    operation_id: &str,
    results: Vec<RepairRepository>,
) -> Result<()> {
    if results.is_empty() {
        return Ok(());
    }
    let locations = repository_locations(shared)?;
    for result in &results {
        if let Some(oid) = &result.resulting_oid {
            let (_, clone) = existing_repository_clone(locations, &result.name)?;
            ensure_repository_proposal_reference(shared, &clone, oid)?;
        }
    }
    let mut state = shared.lock_state()?;
    let repair = find_repair_mut(&mut state.persistent.repairs, operation_id)?;
    repair.repositories = results;
    shared.persist_locked(&state)
}

/// Take an approved repair's repository commits into their integrations.
/// The caller holds `git_operation`.
pub(super) fn adopt_repair_repository_results(
    shared: &Shared,
    repair: &RepairRecord,
) -> Result<()> {
    let recorded = shared
        .lock_state()?
        .persistent
        .integration
        .repositories
        .clone();
    // A repository the manager does not integrate yet gains an integration
    // only when the repair changed something there: a worktree the chat
    // opened and left where the repair started there adds nothing to land.
    let adopted = repair
        .repositories
        .iter()
        .filter_map(|part| {
            let oid = part.resulting_oid.clone()?;
            let integrated = recorded
                .iter()
                .any(|integration| integration.name == part.name);
            (integrated || Some(&oid) != part.before_oid.as_ref())
                .then(|| (part.name.clone(), part.before_oid.clone(), oid))
        })
        .collect::<Vec<_>>();
    if adopted.is_empty() {
        return Ok(());
    }
    let locations = repository_locations(shared)?;
    let mut updated = Vec::new();
    for (name, before_oid, oid) in adopted {
        let (parsed, clone) = existing_repository_clone(locations, &name)?;
        let mut integration = match recorded.iter().find(|integration| integration.name == name) {
            Some(existing) => existing.clone(),
            None => {
                let observed = observe_clone(&clone)?;
                hold_for_landing(shared, locations, &parsed)?;
                // Set base_oid to before_oid, not observed.head, so sync merges commits added while
                // the repair ran.
                RepositoryIntegration {
                    base_oid: before_oid,
                    ..new_repository_integration(shared, &name, &observed)
                }
            }
        };
        reset_repository_worktree(shared, &clone, &integration.worktree, &oid)?;
        integration.oid = Some(oid);
        if repair.operation == GitOperationKind::MergeRepository {
            // What the clone's branch gained is part of the result now.
            if let Some(target) = repair
                .repositories
                .iter()
                .find(|part| part.name == integration.name)
                .and_then(|part| part.target_oid.clone())
            {
                let head = optional_commit(&clone, "HEAD")?;
                if head.as_deref() == Some(target.as_str()) {
                    integration.base_oid = Some(target);
                }
            }
        }
        publish_repository_integration(&clone, &integration)?;
        updated.push(integration);
    }
    let mut state = shared.lock_state()?;
    for integration in updated {
        store_repository_integration(&mut state.persistent, integration);
    }
    shared.persist_locked(&state)
}

pub(super) fn repair_repositories_patch(
    shared: &Shared,
    results: &[RepairRepository],
) -> Result<Vec<u8>> {
    let mut patch = Vec::new();
    if results.iter().all(|part| part.resulting_oid.is_none()) {
        return Ok(patch);
    }
    let locations = repository_locations(shared)?;
    for part in results {
        let Some(head) = &part.resulting_oid else {
            continue;
        };
        if Some(head) == part.before_oid.as_ref() {
            continue;
        }
        let (_, clone) = existing_repository_clone(locations, &part.name)?;
        let base = match &part.before_oid {
            Some(base) => base.clone(),
            None => git_stdout(&clone, ["hash-object", "-t", "tree", "/dev/null"])?,
        };
        let range = format!("{base}..{head}");
        let source = format!("--src-prefix=a/app-repositories/{}/", part.name);
        let destination = format!("--dst-prefix=b/app-repositories/{}/", part.name);
        let output = run_git_raw(
            &clone,
            [
                "diff",
                "--binary",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                source.as_str(),
                destination.as_str(),
                range.as_str(),
                "--",
            ],
            usize::try_from(MAX_REPAIR_PATCH_BYTES).unwrap_or(usize::MAX),
        )?;
        if !output.status.success() {
            bail!(
                "read the repair's patch in {}: {}",
                part.name,
                bounded_output(&output.stderr)
            );
        }
        patch.extend_from_slice(&output.stdout);
    }
    Ok(patch)
}

pub(super) struct CheckedRepairWorktrees {
    /// The chat's worktree in each repository it works in for the repair, in
    /// the repair's order, then those joining it.
    pub(super) worktrees: Vec<RepositoryWorktree>,
    pub(super) joined: Vec<RepairRepository>,
}

/// Validates repair worktrees registered at binding: each must belong to the chat's clone; named
/// repair repos must stand cleanly at the repair's start where the Mutator opened them, while other
/// configured repos join ([`repair_part_joining`]) and build on their start.
pub(super) fn check_registered_repair_worktrees(
    shared: &Shared,
    repair: &RepairRecord,
    registered: &[RepositoryWorktree],
) -> Result<CheckedRepairWorktrees> {
    let mut checked = CheckedRepairWorktrees {
        worktrees: Vec::new(),
        joined: Vec::new(),
    };
    for part in &repair.repositories {
        let worktree = registered
            .iter()
            .find(|worktree| worktree.name == part.name)
            .ok_or_else(|| {
                anyhow!(
                    "the repair chat registered no worktree in {}, where the repair works",
                    part.name
                )
            })?;
        let (path, tree) = repair_worktree_of_clone(shared, part, worktree)?;
        require_agent_worktree_clean(
            &tree,
            &format!("the repair chat's worktree in {}", part.name),
        )?;
        let head = agent_optional_head(&tree)?;
        ensure!(
            head == part.before_oid,
            "the repair chat's worktree in {} is at {}, not the repair's start there, {}",
            part.name,
            head.as_deref().unwrap_or("no commit"),
            part.before_oid.as_deref().unwrap_or("no commit")
        );
        checked.worktrees.push(RepositoryWorktree {
            name: part.name.clone(),
            worktree: path,
        });
    }
    for worktree in registered {
        if repair
            .repositories
            .iter()
            .any(|part| part.name == worktree.name)
        {
            continue;
        }
        let part = repair_part_joining(shared, &worktree.name)?;
        checked
            .worktrees
            .push(repair_worktree_building_on(shared, &part, worktree)?);
        checked.joined.push(part);
    }
    Ok(checked)
}

/// Adds newly registered worktrees to `existing` without re-checking already-bound ones (the chat
/// may have moved on). New entries must belong to the chat's clone and build on the repair's start
/// (agent work may already have begun); un-named repos join ([`repair_part_joining`]), and final
/// results are checked in `repair_chat_repositories`.
pub(super) fn check_added_repair_worktrees(
    shared: &Shared,
    repair: &RepairRecord,
    existing: &RepairChatBinding,
    registered: &[RepositoryWorktree],
) -> Result<CheckedRepairWorktrees> {
    let mut checked = CheckedRepairWorktrees {
        worktrees: existing.repositories.clone(),
        joined: Vec::new(),
    };
    for worktree in registered {
        let named = repair
            .repositories
            .iter()
            .find(|part| part.name == worktree.name);
        if named.is_some()
            && checked.worktrees.iter().any(|known| {
                known.name == worktree.name
                    && Some(&known.worktree) == canonical_existing(&worktree.worktree).ok().as_ref()
            })
        {
            continue;
        }
        let part = match named {
            Some(part) => part.clone(),
            None => {
                let part = repair_part_joining(shared, &worktree.name)?;
                checked.joined.push(part.clone());
                part
            }
        };
        let added = repair_worktree_building_on(shared, &part, worktree)?;
        checked.worktrees.retain(|known| known.name != part.name);
        checked.worktrees.push(added);
    }
    checked.worktrees.sort_by_key(|worktree| {
        (
            repair
                .repositories
                .iter()
                .position(|part| part.name == worktree.name)
                .unwrap_or(usize::MAX),
            worktree.name.clone(),
        )
    });
    Ok(checked)
}

fn repair_worktree_of_clone(
    shared: &Shared,
    part: &RepairRepository,
    worktree: &RepositoryWorktree,
) -> Result<(PathBuf, seeddesk_agent_git::AgentTree)> {
    ensure!(
        worktree.worktree.is_absolute(),
        "the repair chat's worktree in {} must be absolute",
        part.name
    );
    let (_, clone) = existing_repository_clone(repository_locations(shared)?, &part.name)?;
    let path = canonical_existing(&worktree.worktree)?;
    let tree = open_clone_worktree(&path, &clone).with_context(|| {
        format!(
            "{} is not a worktree of {}'s clone",
            path.display(),
            part.name
        )
    })?;
    Ok((path, tree))
}

fn repair_worktree_building_on(
    shared: &Shared,
    part: &RepairRepository,
    worktree: &RepositoryWorktree,
) -> Result<RepositoryWorktree> {
    let (path, tree) = repair_worktree_of_clone(shared, part, worktree)?;
    let (_, clone) = existing_repository_clone(repository_locations(shared)?, &part.name)?;
    let head = agent_optional_head(&tree)?;
    let start = part.before_oid.as_deref().unwrap_or("no commit");
    ensure!(
        contains(&clone, head.as_deref(), part.before_oid.as_deref())?,
        "the repair chat's worktree in {name} is at {}, which does not build on the repair's \
         start there, {start}; merge {start} into it, and the Mutator registers it again",
        head.as_deref().unwrap_or("no commit"),
        name = part.name,
    );
    Ok(RepositoryWorktree {
        name: part.name.clone(),
        worktree: path,
    })
}

/// Mapping reductions in each repository's own committed trees, named below
/// `app-repositories/<name>/` for the repair's exact decision.
pub(super) fn repair_repository_test_selection_paths(
    shared: &Shared,
    results: &[RepairRepository],
    changed_paths: &[String],
) -> Result<Vec<String>> {
    let mut sensitive = Vec::new();
    for part in results {
        let Some(head) = &part.resulting_oid else {
            continue;
        };
        let prefix = format!("app-repositories/{}/", part.name);
        let paths = changed_paths
            .iter()
            .filter_map(|path| path.strip_prefix(&prefix).map(str::to_owned))
            .collect::<Vec<_>>();
        if !paths
            .iter()
            .any(|path| path.rsplit('/').next() == Some("tjm.json"))
        {
            continue;
        }
        let (_, clone) = existing_repository_clone(repository_locations(shared)?, &part.name)?;
        sensitive.extend(
            repair_test_selection_paths(&clone, part.before_oid.as_deref(), head, &paths)?
                .into_iter()
                .map(|path| format!("{prefix}{path}")),
        );
    }
    Ok(sensitive)
}

pub(super) fn repair_repository_changed_paths(
    shared: &Shared,
    results: &[RepairRepository],
) -> Result<Vec<String>> {
    let mut changed = Vec::new();
    if results
        .iter()
        .all(|part| part.resulting_oid.is_none() || part.resulting_oid == part.before_oid)
    {
        return Ok(changed);
    }
    let locations = repository_locations(shared)?;
    for part in results {
        let Some(head) = &part.resulting_oid else {
            continue;
        };
        if Some(head) == part.before_oid.as_ref() {
            continue;
        }
        let (_, clone) = existing_repository_clone(locations, &part.name)?;
        match classify_repository_range(
            &clone,
            &part.name,
            part.before_oid.as_deref(),
            head,
            "accepted repair",
        )? {
            Eligibility::Eligible(paths) => changed.extend(paths),
            Eligibility::Ineligible(reason) => bail!("{reason}"),
        }
    }
    Ok(changed)
}

/// The repositories whose integration holds work their clone's branch has
/// not landed yet. A proposal working in one of them has not landed, whatever
/// canonical says.
pub(super) fn repositories_awaiting_landing(
    state: &PersistentState,
) -> std::collections::BTreeSet<String> {
    state
        .integration
        .repositories
        .iter()
        .filter(|integration| integration.has_work())
        .map(|integration| integration.name.clone())
        .collect()
}

pub(super) fn awaits_repository_landing(
    proposal: &ProposalRecord,
    awaiting: &std::collections::BTreeSet<String>,
) -> bool {
    proposal
        .repositories
        .iter()
        .any(|part| awaiting.contains(&part.name))
}

/// Release every landing hold of this manager's on a clone it records no
/// integration of: one a manager stopped between taking it and recording the
/// integration it was for.
pub(super) fn release_stray_landing_holds(shared: &Shared) -> Result<()> {
    let locations = repository_locations(shared)?;
    let holder = landing::landing_holder(&repository_key(shared));
    let directories = match fs::read_dir(locations.store().join(".holds")) {
        Ok(directories) => directories,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).context("list the asset repositories' holds"),
    };
    let recorded = shared
        .lock_state()?
        .persistent
        .integration
        .repositories
        .iter()
        .map(|integration| integration.name.clone())
        .collect::<std::collections::BTreeSet<_>>();
    for directory in directories {
        let directory = directory.context("list the asset repositories' holds")?;
        let Some(name) = directory.file_name().to_str().map(ToOwned::to_owned) else {
            continue;
        };
        if recorded.contains(&name) {
            continue;
        }
        let Ok(parsed) = RepositoryName::parse(&name) else {
            continue;
        };
        let ours = holds::read_hold(locations, &parsed, HoldKind::Landing, &holder)
            .with_context(|| format!("read {name}'s holds"))?
            .is_some_and(|hold| hold.record.is_some());
        if ours && !repository_in_use(&shared.lock_state()?.persistent, &name) {
            release_landing_hold(shared, locations, &parsed);
        }
    }
    Ok(())
}

/// Every path `proposal`'s recorded repository commits change, classified
/// again here.
pub(super) fn proposal_repository_paths(
    shared: &Shared,
    proposal: &ProposalRecord,
) -> Result<Eligibility<Vec<String>>> {
    let mut paths = Vec::new();
    if proposal.repositories.is_empty() {
        return Ok(Eligibility::Eligible(paths));
    }
    let locations = repository_locations(shared)?;
    for part in &proposal.repositories {
        let (_, clone) = existing_repository_clone(locations, &part.name)?;
        match classify_repository_range(
            &clone,
            &part.name,
            part.base_oid.as_deref(),
            &part.commit_oid,
            "proposal",
        )? {
            Eligibility::Eligible(changed) => paths.extend(changed),
            Eligibility::Ineligible(reason) => return Ok(Eligibility::Ineligible(reason)),
        }
    }
    Ok(Eligibility::Eligible(paths))
}
