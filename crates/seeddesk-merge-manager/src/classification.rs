use super::*;

use seeddesk_workflow::chat_range::{
    merged_in_commits, paths_less_merged_in, OwnTree, RepositoryGit,
};
use seeddesk_workflow::preview_closure::{GitRevisionTree, RevisionTree, SourceWalkRefusal};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn require_worktree_clean(worktree: &Path, label: &str) -> Result<()> {
    if !worktree_is_clean(worktree)? {
        bail!("{label} contains modified, staged, or untracked files");
    }
    Ok(())
}

/// Ignores uncommitted changes in nested repos (gates may write them, avoids nested git); moved
/// submodule commits still count.
pub(super) fn worktree_is_clean(worktree: &Path) -> Result<bool> {
    Ok(git_stdout(
        worktree,
        [
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--ignore-submodules=dirty",
        ],
    )?
    .is_empty())
}

/// Every candidate is still gated; documentation classification only affects preview and runtime
/// handover.
/// Preview eligibility comes from the standing-binary closure; stable-boundary ranges require
/// matching approval and a whole-session restart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RangeClass {
    DocumentationOnly,
    GenerationOnly,
    StableBoundary { stable_paths: Vec<String> },
}

impl RangeClass {
    pub(super) fn is_stable(&self) -> bool {
        matches!(self, Self::StableBoundary { .. })
    }
}

/// The integration worktree accumulates all merged-but-unlanded proposals, so whole-range checks
/// permit stable paths only when the batch includes an approved stable-boundary proposal.
pub(super) fn integration_batch_allows_stable(proposals: &[ProposalRecord]) -> bool {
    proposals.iter().any(|proposal| {
        !proposal.hot_reloadable
            && !proposal.documentation_only
            && matches!(
                proposal.status,
                ProposalStatus::Integrating
                    | ProposalStatus::Integrated { .. }
                    | ProposalStatus::AwaitingConflictRepair { .. }
                    | ProposalStatus::AwaitingRepairApproval { .. }
            )
    })
}

pub(super) fn batch_allows_stable(shared: &Shared) -> Result<bool> {
    let state = shared.lock_state()?;
    let repair_authorized = state
        .persistent
        .stable_repair_authorization
        .as_deref()
        .is_some_and(|operation_id| {
            state.persistent.repairs.iter().any(|repair| {
                repair.operation_id == operation_id
                    && !matches!(
                        repair.status,
                        RepairStatus::Rejected | RepairStatus::Superseded
                    )
            })
        });
    Ok(integration_batch_allows_stable(&state.persistent.proposals) || repair_authorized)
}

/// Excludes prior repair authorizations so a new LLM attempt cannot add unapproved stable edits.
pub(super) fn source_batch_allows_stable(shared: &Shared) -> Result<bool> {
    let state = shared.lock_state()?;
    Ok(integration_batch_allows_stable(&state.persistent.proposals))
}

pub(super) fn stable_range_rejection(label: &str, stable_paths: &[String]) -> String {
    format!(
        "{label} changes stable/broker-owned paths and requires manual integration: {}",
        stable_paths.join(", ")
    )
}

pub(super) struct StableAllowance {
    /// An approval in the batch covers any of it.
    any: bool,
    /// Ranges of integrated Markdown-only proposals: each covers the Markdown
    /// it changed, as long as the candidate holds it exactly as approved.
    documentation: Vec<ApprovedRange>,
}

impl From<bool> for StableAllowance {
    fn from(any: bool) -> Self {
        Self {
            any,
            documentation: Vec::new(),
        }
    }
}

pub(super) fn batch_allowance(shared: &Shared) -> Result<StableAllowance> {
    let any = batch_allows_stable(shared)?;
    batch_allowance_with(shared, any)
}

/// Docs-only approvals cover only the exact Markdown contents approved, in case a later standing
/// binary embeds them.
pub(super) fn batch_allowance_with(shared: &Shared, any: bool) -> Result<StableAllowance> {
    let state = shared.lock_state()?;
    Ok(StableAllowance {
        any,
        documentation: state
            .persistent
            .proposals
            .iter()
            .filter(|proposal| {
                proposal.documentation_only
                    && proposal.approved_unix_ms.is_some()
                    && matches!(proposal.status, ProposalStatus::Integrated { .. })
            })
            .map(|proposal| ApprovedRange {
                base_oid: proposal.base_oid.clone(),
                commit_oid: proposal.commit_oid.clone(),
            })
            .collect(),
    })
}

impl StableAllowance {
    fn uncovered(
        &self,
        repository: &Path,
        candidate_oid: &str,
        stable_paths: &[String],
    ) -> Result<Vec<String>> {
        if self.any {
            return Ok(Vec::new());
        }
        let mut uncovered = stable_paths.to_vec();
        if self.documentation.is_empty()
            || !uncovered
                .iter()
                .any(|path| repository_apps::is_markdown_path(path))
        {
            return Ok(uncovered);
        }
        let candidate = GitRevisionTree::at(repository, candidate_oid)?;
        for range in &self.documentation {
            if uncovered.is_empty() {
                break;
            }
            let Some(listed) =
                approved_range_paths(repository, &range.base_oid, &range.commit_oid)?
            else {
                continue;
            };
            let before = GitRevisionTree::at(repository, &range.base_oid)?;
            let after = GitRevisionTree::at(repository, &range.commit_oid)?;
            uncovered.retain(|path| {
                let approved = after.entries().get(path);
                !repository_apps::is_markdown_path(path)
                    || !listed.contains(path)
                    || approved != candidate.entries().get(path)
                    || approved == before.entries().get(path)
            });
        }
        Ok(uncovered)
    }
}

/// Final refusal for exact commits: deterministic on retry, so callers must recognize it via `?`
/// and never retry it as a transient failure.
#[derive(Debug)]
pub(super) struct ClassRefusal {
    reason: String,
    stable_paths: Vec<String>,
}

impl std::fmt::Display for ClassRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.reason)
    }
}

impl std::error::Error for ClassRefusal {}

impl ClassRefusal {
    /// What the refused change does, for the person, after "It ".
    pub(super) fn explanation(&self) -> String {
        if self.stable_paths.is_empty() {
            return format!("cannot be merged automatically: {}", self.reason);
        }
        format!(
            "changes files that are built into parts of SeedDesk which keep running until a restart ({}), and nobody approved that",
            self.stable_paths.join(", ")
        )
    }
}

/// The classified range, or a [`ClassRefusal`] when `allowance` does not
/// cover what it is. Every other error is a failure to find out.
pub(super) fn require_range_within_class(
    repository: &Path,
    base_oid: &str,
    candidate_oid: &str,
    label: &str,
    allowance: impl Into<StableAllowance>,
) -> Result<ClassifiedRange> {
    let refusal = match classify_range(repository, base_oid, candidate_oid, label)? {
        Eligibility::Eligible(classified) => {
            let RangeClass::StableBoundary { stable_paths } = &classified.class else {
                return Ok(classified);
            };
            let uncovered = allowance
                .into()
                .uncovered(repository, candidate_oid, stable_paths)?;
            if uncovered.is_empty() {
                return Ok(classified);
            }
            ClassRefusal {
                reason: stable_range_rejection(label, &uncovered),
                stable_paths: uncovered,
            }
        }
        Eligibility::Ineligible(reason) => ClassRefusal {
            reason,
            stable_paths: Vec::new(),
        },
    };
    Err(refusal.into())
}

/// The paths an approved range itself changed, by the shared range rule.
///
/// This is the path list [`classify_chat_range`] computes without the standing
/// closure walk: the list the press's offer, notice, and card were computed
/// from. An ineligible range covers nothing.
fn approved_range_paths(
    repository: &Path,
    base_oid: &str,
    commit_oid: &str,
) -> Result<Option<BTreeSet<String>>> {
    let merged_in = merged_in_commits(&RepositoryGit::at(repository), base_oid, commit_oid, None)
        .context("read what approved range merged into its own line")?;
    match classify_plain_range(
        repository,
        base_oid,
        commit_oid,
        "approved range",
        &merged_in,
    )? {
        Eligibility::Eligible(paths) => Ok(Some(paths.into_iter().collect())),
        Eligibility::Ineligible(_) => Ok(None),
    }
}

/// Whether the plain difference `before..after` changes anything a
/// Markdown-only approval may not change.
///
/// Nothing is subtracted: once a Markdown-only proposal joins an integration,
/// the resulting difference must change only Markdown paths.
pub(super) fn beyond_approved_markdown(
    repository: &Path,
    before: &str,
    after: &str,
    label: &str,
) -> Result<Option<ClassRefusal>> {
    match classify_plain_range(repository, before, after, label, &[])? {
        Eligibility::Ineligible(reason) => Ok(Some(ClassRefusal {
            reason,
            stable_paths: Vec::new(),
        })),
        Eligibility::Eligible(paths) => {
            let mut non_markdown = paths
                .into_iter()
                .filter(|path| !repository_apps::is_markdown_path(path))
                .collect::<Vec<_>>();
            if non_markdown.is_empty() {
                return Ok(None);
            }
            non_markdown.sort();
            non_markdown.dedup();
            Ok(Some(ClassRefusal {
                reason: format!(
                    "it was approved as a documentation change, and merging it would also change {}",
                    non_markdown.join(", ")
                ),
                stable_paths: Vec::new(),
            }))
        }
    }
}

/// The [`ClassRefusal`] in `error`, or the error itself when it is none.
pub(super) fn class_refusal(error: anyhow::Error) -> Result<ClassRefusal> {
    error.downcast::<ClassRefusal>()
}

fn within_class(
    classified: Eligibility<RangeClass>,
    label: &str,
    allow_stable: bool,
) -> Result<Eligibility<()>> {
    match classified {
        Eligibility::Eligible(RangeClass::DocumentationOnly) => Ok(Eligibility::Eligible(())),
        Eligibility::Eligible(RangeClass::GenerationOnly) => Ok(Eligibility::Eligible(())),
        Eligibility::Eligible(RangeClass::StableBoundary { .. }) if allow_stable => {
            Ok(Eligibility::Eligible(()))
        }
        Eligibility::Eligible(RangeClass::StableBoundary { stable_paths }) => Ok(
            Eligibility::Ineligible(stable_range_rejection(label, &stable_paths)),
        ),
        Eligibility::Ineligible(reason) => Ok(Eligibility::Ineligible(reason)),
    }
}

#[cfg(test)]
pub(super) fn classify_range_class(
    repository: &Path,
    base_oid: &str,
    candidate_oid: &str,
    label: &str,
) -> Result<Eligibility<RangeClass>> {
    match classify_range(repository, base_oid, candidate_oid, label)? {
        Eligibility::Eligible(classified) => Ok(Eligibility::Eligible(classified.class)),
        Eligibility::Ineligible(reason) => Ok(Eligibility::Ineligible(reason)),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ClassifiedRange {
    pub(super) class: RangeClass,
    pub(super) changed_paths: Vec<String>,
}

/// Excludes merged-in commits (classified, gated, and approved where written) so chat, gate, and
/// qualification match, while the manager still classifies the range itself rather than trusting
/// clients.
/// By contrast, the combined integration candidate keeps every proposal merged into it.
pub(super) fn classify_chat_range(
    repository: &Path,
    base_oid: &str,
    candidate_oid: &str,
    label: &str,
) -> Result<Eligibility<ClassifiedRange>> {
    let merged_in = merged_in_commits(
        &RepositoryGit::at(repository),
        base_oid,
        candidate_oid,
        None,
    )
    .with_context(|| format!("read what {label} merged into its own line"))?;
    classify_range_less(repository, base_oid, candidate_oid, label, &merged_in)
}

pub(super) fn classify_chat_range_class(
    repository: &Path,
    base_oid: &str,
    candidate_oid: &str,
    label: &str,
) -> Result<Eligibility<RangeClass>> {
    match classify_chat_range(repository, base_oid, candidate_oid, label)? {
        Eligibility::Eligible(classified) => Ok(Eligibility::Eligible(classified.class)),
        Eligibility::Ineligible(reason) => Ok(Eligibility::Ineligible(reason)),
    }
}

pub(super) fn classify_chat_range_within_class(
    repository: &Path,
    base_oid: &str,
    candidate_oid: &str,
    label: &str,
    allow_stable: bool,
) -> Result<Eligibility<()>> {
    within_class(
        classify_chat_range_class(repository, base_oid, candidate_oid, label)?,
        label,
        allow_stable,
    )
}

pub(super) fn classify_range(
    repository: &Path,
    base_oid: &str,
    candidate_oid: &str,
    label: &str,
) -> Result<Eligibility<ClassifiedRange>> {
    classify_range_less(repository, base_oid, candidate_oid, label, &[])
}

/// Classifies `base_oid..candidate_oid` minus `merged_in` without checking what a running SeedDesk
/// is built from, refusing disallowed paths or non-regular tree entries.
/// Asset repository ranges are classified by this alone.
pub(super) fn classify_plain_range(
    repository: &Path,
    base_oid: &str,
    candidate_oid: &str,
    label: &str,
    merged_in: &[String],
) -> Result<Eligibility<Vec<String>>> {
    let range = format!("{base_oid}..{candidate_oid}");
    let output = run_git_raw(
        repository,
        [
            "diff",
            "--raw",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "-z",
            &range,
            "--",
        ],
        MAX_MERGE_MANAGER_MESSAGE_BYTES,
    )?;
    if !output.status.success() {
        bail!(
            "classify {label}: {}",
            bounded_output(if output.stderr.is_empty() {
                &output.stdout
            } else {
                &output.stderr
            })
        );
    }
    if output.stdout.len() > MAX_MERGE_MANAGER_MESSAGE_BYTES {
        return Ok(Eligibility::Ineligible(format!(
            "{label} changed-path list exceeds the manager protocol limit"
        )));
    }
    let changed_paths = match parse_raw_diff_paths(&output.stdout, label) {
        Ok(paths) => paths,
        Err(error) => return Ok(Eligibility::Ineligible(format!("{error:#}"))),
    };
    let changed_paths = paths_less_merged_in(
        &RepositoryGit::at(repository),
        base_oid,
        OwnTree::Commit(candidate_oid),
        changed_paths,
        merged_in,
    )
    .with_context(|| format!("subtract what {label} merged in"))?;
    let mut forbidden = changed_paths
        .iter()
        .filter(|path| forbidden_proposal_input(path))
        .cloned()
        .collect::<Vec<_>>();
    if !forbidden.is_empty() {
        forbidden.sort();
        forbidden.dedup();
        return Ok(Eligibility::Ineligible(format!(
            "{label} changes paths that can never be proposal inputs and requires manual integration: {}",
            forbidden.join(", ")
        )));
    }
    Ok(Eligibility::Eligible(changed_paths))
}

/// A path belongs to this range unless the candidate holds it identically to a `merged_in` ancestor
/// that changed it (`paths_less_merged_in`).
/// Paths are still read from the whole range because non-regular tree entries reject an integration
/// regardless.
fn classify_range_less(
    repository: &Path,
    base_oid: &str,
    candidate_oid: &str,
    label: &str,
    merged_in: &[String],
) -> Result<Eligibility<ClassifiedRange>> {
    let changed_paths =
        match classify_plain_range(repository, base_oid, candidate_oid, label, merged_in)? {
            Eligibility::Eligible(paths) => paths,
            Eligibility::Ineligible(reason) => return Ok(Eligibility::Ineligible(reason)),
        };
    // What the range is once nothing it changed is compiled into a standing
    // binary. Markdown can be: a program may embed it like any other file.
    let replaceable = if !changed_paths.is_empty()
        && changed_paths
            .iter()
            .all(|path| repository_apps::is_markdown_path(path))
    {
        RangeClass::DocumentationOnly
    } else {
        RangeClass::GenerationOnly
    };
    // A range touching nothing a standing binary could be built from cannot
    // have changed one, so it is classified from its changed-path list alone.
    if !changed_paths
        .iter()
        .any(|path| could_be_a_standing_input(path))
    {
        return Ok(Eligibility::Eligible(ClassifiedRange {
            class: replaceable,
            changed_paths,
        }));
    }
    let mut stable_paths =
        match standing_closure_changes_between(repository, base_oid, candidate_oid) {
            Ok(paths) => paths,
            // Fail closed to StableBoundary on SourceWalkRefusal; propagate Git failures.
            Err(error) if error.is::<SourceWalkRefusal>() => {
                return Ok(Eligibility::Eligible(ClassifiedRange {
                    class: RangeClass::StableBoundary {
                        stable_paths: changed_paths
                            .iter()
                            .filter(|path| could_be_a_standing_input(path))
                            .cloned()
                            .collect(),
                    },
                    changed_paths,
                }));
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("classify what {label} changes in the running session")
                })
            }
        };
    if !merged_in.is_empty() {
        // Closure walk spans merged-in sides too, so restrict to paths this range itself changed.
        let own = changed_paths.iter().collect::<BTreeSet<_>>();
        stable_paths.retain(|path| own.contains(path));
    }
    if !stable_paths.is_empty() {
        return Ok(Eligibility::Eligible(ClassifiedRange {
            class: RangeClass::StableBoundary { stable_paths },
            changed_paths,
        }));
    }
    Ok(Eligibility::Eligible(ClassifiedRange {
        class: replaceable,
        changed_paths,
    }))
}

/// Broader than standing closure because the manager runs the scratch worktree's copy of `scripts/`
/// and `tests/vm/`: an untrusted repair rewriting its own judge stops for a person unless edited by
/// Astra, Sol, or Opus.
/// Job-selection mapping reductions are classified separately from the two committed trees.
pub(super) fn judges_its_own_acceptance(path: &str) -> bool {
    path.starts_with("scripts/")
        || path == "tests/vm"
        || path.starts_with("tests/vm/")
        || path.rsplit('/').next() == Some("TestJobDefinitions.json")
        || is_app_license_exceptions(path)
        || is_asset_repository_settings(path)
        || seeddesk_workflow::merge_manager_protocol::is_dependency_audit_path(path)
}

/// Widening the third-party license policy or its file exceptions requires human approval
/// regardless of which model made the edit.
/// Because it sits under `scripts/`, it is already listed among acceptance-harness paths.
pub(super) const THIRD_PARTY_LICENSE_POLICY: &str = "scripts/third_party_license_policy.json";

/// App-level license exceptions (`apps/<id>/` or `app-repositories/<name>/<id>/`) are read by the
/// license check like the policy itself.
/// They require the same human decision and count as acceptance-harness paths despite lying inside
/// the app.
pub(super) const APP_LICENSE_EXCEPTIONS: &str = "third-party-license-exceptions.json";

fn is_app_license_exceptions(path: &str) -> bool {
    matches!(
        seeddesk_core::repository_apps::application_of(path),
        Some((_, APP_LICENSE_EXCEPTIONS))
    )
}

/// Top-level asset-repo settings can opt apps out of SeedDesk's permissive-license and dependency
/// policies, so edits require human approval.
/// Files are matched under `app-repositories/<name>/` as the job model composes them.
pub(super) const ASSET_REPOSITORY_SETTINGS: &str = "seeddesk-app-repository.toml";

fn is_asset_repository_settings(path: &str) -> bool {
    matches!(
        seeddesk_core::repository_apps::repository_of(path),
        Some((_, ASSET_REPOSITORY_SETTINGS))
    )
}

pub(super) fn needs_a_person_whatever_the_model(path: &str) -> bool {
    path == THIRD_PARTY_LICENSE_POLICY
        || is_app_license_exceptions(path)
        || is_asset_repository_settings(path)
        || seeddesk_workflow::merge_manager_protocol::is_dependency_audit_path(path)
}

pub(super) fn normalize_repair_decision_path_classes(
    broker_paths: &mut Vec<String>,
    acceptance_paths: &mut Vec<String>,
) {
    let mut actual_broker_paths = Vec::with_capacity(broker_paths.len());
    for path in std::mem::take(broker_paths) {
        if judges_its_own_acceptance(&path) {
            acceptance_paths.push(path);
        } else {
            actual_broker_paths.push(path);
        }
    }
    actual_broker_paths.sort();
    actual_broker_paths.dedup();
    acceptance_paths.sort();
    acceptance_paths.dedup();
    *broker_paths = actual_broker_paths;
}

pub(super) fn normalize_loaded_repair_decision_phase(phase: &mut ManagerPhase) {
    if let ManagerPhase::AwaitingUnexpectedRepairDecision {
        broker_paths,
        acceptance_paths,
        ..
    } = phase
    {
        normalize_repair_decision_path_classes(broker_paths, acceptance_paths);
    }
}

pub(super) fn normalize_loaded_repair_decision_state(state: &mut PersistentState) {
    normalize_loaded_repair_decision_phase(&mut state.phase);
    if let ManagerPhase::AwaitingUnexpectedRepairDecision {
        operation_id,
        broker_paths,
        ..
    } = &state.phase
    {
        if broker_paths.is_empty()
            && state.stable_repair_authorization.as_deref() == Some(operation_id.as_str())
        {
            state.stable_repair_authorization = None;
        }
    }
}

pub(super) fn normalize_loaded_repair_decision_event(event: &mut ManagerEventKind) {
    if let ManagerEventKind::UnexpectedRepairDecision {
        broker_paths,
        acceptance_paths,
        ..
    } = event
    {
        normalize_repair_decision_path_classes(broker_paths, acceptance_paths);
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct RepairDecisionPaths {
    /// A source refusal always needs a person, whatever the model or batch.
    pub(super) source_refusal: Option<String>,
    pub(super) broker_paths: Vec<String>,
    pub(super) acceptance_paths: Vec<String>,
}

impl RepairDecisionPaths {
    pub(super) fn needs_a_person_whatever_the_model(&self) -> bool {
        self.source_refusal.is_some()
            || self
                .acceptance_paths
                .iter()
                .any(|path| needs_a_person_whatever_the_model(path))
    }

    pub(super) fn allows_broker_changes(&self) -> bool {
        !self.broker_paths.is_empty()
    }

    pub(super) fn requires_explicit_decision(&self, source_batch_allows_broker: bool) -> bool {
        self.source_refusal.is_some()
            || !self.acceptance_paths.is_empty()
            || (!self.broker_paths.is_empty() && !source_batch_allows_broker)
    }

    pub(super) fn result_allows_broker(&self, source_batch_allows_broker: bool) -> bool {
        self.allows_broker_changes() || source_batch_allows_broker
    }
}

pub(super) fn repair_decision_label(paths: &RepairDecisionPaths) -> &'static str {
    match (
        paths.broker_paths.is_empty(),
        paths.acceptance_paths.is_empty(),
    ) {
        (false, false) => "broker and acceptance-harness changes",
        (false, true) => "broker changes",
        (true, false) => "acceptance-harness changes",
        (true, true) => "repair changes",
    }
}

/// Broker paths use the shared closure rule across both commits so module-edge changes match every
/// Mutator classification.
/// Only the repair chat's own paths count, excluding synchronization merges from canonical.
pub(super) fn repair_paths_requiring_a_decision(
    repository: &Path,
    base_oid: &str,
    repaired_oid: &str,
    changed_paths: &[String],
) -> Result<RepairDecisionPaths> {
    let mut acceptance_paths = changed_paths
        .iter()
        .filter(|path| judges_its_own_acceptance(path))
        .cloned()
        .collect::<Vec<_>>();
    acceptance_paths.extend(repair_test_selection_paths(
        repository,
        Some(base_oid),
        repaired_oid,
        changed_paths,
    )?);
    let mut broker_paths = Vec::new();
    let mut source_refusal = None;
    if changed_paths
        .iter()
        .any(|path| could_be_a_standing_input(path))
    {
        match standing_closure_changes_between(repository, base_oid, repaired_oid) {
            Ok(paths) => broker_paths.extend(
                paths
                    .into_iter()
                    .filter(|path| changed_paths.contains(path)),
            ),
            Err(error) if error.is::<SourceWalkRefusal>() => {
                source_refusal = Some(format!("{error:#}"));
                broker_paths.extend(
                    changed_paths
                        .iter()
                        .filter(|path| could_be_a_standing_input(path))
                        .cloned(),
                );
            }
            Err(error) => {
                return Err(error)
                    .context("classify what the repair changes in the running session")
            }
        }
    }
    broker_paths.sort();
    broker_paths.dedup();
    acceptance_paths.sort();
    acceptance_paths.dedup();
    Ok(RepairDecisionPaths {
        source_refusal,
        broker_paths,
        acceptance_paths,
    })
}

/// Returns root code changed by `base_oid..head_oid` for unattended commits (auto-repair or
/// conflict resolution) when the root-code stop is on.
/// Reads the stop setting from the person's settings file at decision time, never from a client.
pub(super) fn root_code_held_by_the_stop(
    shared: &Shared,
    base_oid: &str,
    head_oid: &str,
    changed_paths: &[String],
) -> Option<RootCodeChanges> {
    if !root_code_stops_automatic_merges(&shared.paths.shared_state_directory) {
        return None;
    }
    match root_code_changes_for_range(
        &shared.paths.repository_root,
        base_oid,
        head_oid,
        changed_paths,
    ) {
        RootCodeChanges::Known { paths } if paths.is_empty() => None,
        root => Some(root),
    }
}

/// The paths a root-code hold names: the root code the range changes or, when
/// the walk cannot answer, every changed path that could be root code.
pub(super) fn root_code_hold_paths(
    root: &RootCodeChanges,
    changed_paths: &[String],
) -> Vec<String> {
    let mut paths = match root {
        RootCodeChanges::Known { paths } => paths.clone(),
        RootCodeChanges::Unknown { .. } => changed_paths
            .iter()
            .filter(|path| could_be_a_standing_input(path))
            .cloned()
            .collect(),
    };
    paths.sort();
    paths.dedup();
    paths
}

/// What a root-code hold tells the person, after "changed ".
pub(super) fn root_code_hold_description(root: &RootCodeChanges) -> String {
    match root {
        RootCodeChanges::Known { paths } => {
            format!("code that runs as root ({})", paths.join(", "))
        }
        RootCodeChanges::Unknown { reason } => format!(
            "files SeedDesk could not classify as code that does or does not run as root ({reason})"
        ),
    }
}

/// The root code a chat's conflict resolution `integration_oid..head_oid`
/// adds to the revision that was approved, `approved_base_oid..approved_oid`,
/// while the person's root-code stop is on.
///
/// A resolution returns to the queue under its proposal's earlier approval,
/// so only what that approval covered may return that way: root code the
/// approved revision's own range listed and changed against its base, which
/// the head holds exactly as that revision does, or root code the head holds
/// as the integration already did, is not the resolution's. A root file the
/// approved revision's own range did not list or left as its base had it was
/// never part of what was approved, so holding it as the approved revision
/// does covers nothing. Asset repository paths are never root code.
pub(super) fn root_code_the_resolution_adds(
    shared: &Shared,
    integration_oid: &str,
    head_oid: &str,
    approved_base_oid: &str,
    approved_oid: &str,
    changed_paths: &[String],
) -> Result<Option<RootCodeChanges>> {
    let seeddesk_paths = changed_paths
        .iter()
        .filter(|path| !path.starts_with("app-repositories/"))
        .cloned()
        .collect::<Vec<_>>();
    let Some(root) = root_code_held_by_the_stop(shared, integration_oid, head_oid, &seeddesk_paths)
    else {
        return Ok(None);
    };
    let RootCodeChanges::Known { mut paths } = root else {
        return Ok(Some(root));
    };
    let Some(listed) = approved_range_paths(
        &shared.paths.repository_root,
        approved_base_oid,
        approved_oid,
    )?
    else {
        return Ok(Some(RootCodeChanges::Known { paths }));
    };
    let head = GitRevisionTree::at(&shared.paths.repository_root, head_oid)?;
    let approved = GitRevisionTree::at(&shared.paths.repository_root, approved_oid)?;
    let approved_base = GitRevisionTree::at(&shared.paths.repository_root, approved_base_oid)?;
    paths.retain(|path| {
        let approved_holds = approved.entries().get(path);
        !listed.contains(path)
            || head.entries().get(path) != approved_holds
            || approved_holds == approved_base.entries().get(path)
    });
    Ok((!paths.is_empty()).then_some(RootCodeChanges::Known { paths }))
}

/// The root code in the validated batch `base_oid..integration_oid` that no
/// press covered, while the person's root-code stop is on.
///
/// Every route by which a commit nobody pressed enters the integration asks
/// the stop itself; this asks once more at landing, over the whole batch, so
/// a route that does not ask cannot land root code unseen. A root path is
/// covered only by a press of the person's own: the covering range's own
/// recomputed path list names it and the integration holds it exactly as that
/// covering commit's own change left it, where that range is the range an
/// integrated proposal had when the person approved it — never the range a
/// later conflict resolution moved it to — or a repair result the person
/// accepted on its exact-patch card. Anything else, such as an automatic
/// approval, an automatic repair's result or the manager's own merges, is
/// asked again here with the person's setting as it stands now.
pub(super) fn root_code_no_press_covered(
    shared: &Shared,
    base_oid: &str,
    integration_oid: &str,
) -> Result<Option<RootCodeChanges>> {
    let changed_paths = match classify_range(
        &shared.paths.repository_root,
        base_oid,
        integration_oid,
        "validated landing candidate",
    )? {
        Eligibility::Eligible(range) => range.changed_paths,
        Eligibility::Ineligible(reason) => bail!("{reason}"),
    };
    let Some(root) = root_code_held_by_the_stop(shared, base_oid, integration_oid, &changed_paths)
    else {
        return Ok(None);
    };
    let RootCodeChanges::Known { paths } = root else {
        return Ok(Some(root));
    };
    let covering = {
        let state = shared.lock_state()?;
        state
            .persistent
            .proposals
            .iter()
            .filter(|proposal| {
                proposal.approved_unix_ms.is_some()
                    && matches!(
                        proposal.status,
                        ProposalStatus::Integrating
                            | ProposalStatus::Integrated { .. }
                            | ProposalStatus::AwaitingConflictRepair { .. }
                            | ProposalStatus::AwaitingRepairApproval { .. }
                    )
            })
            .filter_map(|proposal| proposal.person_approved_range.as_ref())
            .filter(|approved| approved.base_oid != approved.commit_oid)
            .map(|approved| (approved.base_oid.clone(), approved.commit_oid.clone()))
            .chain(
                state
                    .persistent
                    .person_accepted_repairs
                    .iter()
                    .map(|repair| (repair.before_oid.clone(), repair.resulting_oid.clone())),
            )
            .collect::<Vec<_>>()
    };
    let repository = &shared.paths.repository_root;
    let integration = GitRevisionTree::at(repository, integration_oid)?;
    let mut uncovered = paths;
    for (before, after) in covering {
        if uncovered.is_empty() {
            break;
        }
        let Some(listed) = approved_range_paths(repository, &before, &after)? else {
            continue;
        };
        let before = GitRevisionTree::at(repository, &before)?;
        let after = GitRevisionTree::at(repository, &after)?;
        uncovered.retain(|path| {
            let own = after.entries().get(path);
            !listed.contains(path)
                || own != integration.entries().get(path)
                || own == before.entries().get(path)
        });
    }
    Ok((!uncovered.is_empty()).then_some(RootCodeChanges::Known { paths: uncovered }))
}

/// Mappings are sensitive where an existing file loses a job or its flake flag.
/// Compare committed trees, including the file's continued existence, rather
/// than trusting the repair's worktree or a client-supplied classification.
pub(super) fn repair_test_selection_paths(
    repository: &Path,
    base_oid: Option<&str>,
    repaired_oid: &str,
    changed_paths: &[String],
) -> Result<Vec<String>> {
    let mappings = changed_paths
        .iter()
        .filter(|path| !path.starts_with("app-repositories/"))
        .filter(|path| path.rsplit('/').next() == Some("tjm.json"))
        .collect::<Vec<_>>();
    let Some(base_oid) = base_oid.filter(|_| !mappings.is_empty()) else {
        return Ok(Vec::new());
    };
    let base = GitRevisionTree::at(repository, base_oid)?;
    let repaired = GitRevisionTree::at(repository, repaired_oid)?;
    let mut sensitive = Vec::new();
    for path in mappings {
        if !base.entries().contains_key(path) {
            continue;
        }
        let before = read_test_mapping(&base, path)?;
        let after = read_test_mapping(&repaired, path)?;
        let directory = path.rsplit_once('/').map_or("", |(directory, _)| directory);
        for (file, old) in before {
            let file_path = if directory.is_empty() {
                file.clone()
            } else {
                format!("{directory}/{file}")
            };
            if !repaired.entries().contains_key(&file_path) {
                continue;
            }
            let loses_job = match after.get(&file) {
                Some(new) => !old.jobs.is_subset(&new.jobs) || (old.flake && !new.flake),
                // Removing an existing entry for a file that remains is
                // sensitive even if that entry previously named no jobs.
                None => true,
            };
            if loses_job {
                sensitive.push(path.clone());
                break;
            }
        }
    }
    Ok(sensitive)
}

#[derive(serde::Deserialize)]
struct TestMappingEntry {
    jobs: BTreeSet<String>,
    #[serde(default)]
    flake: bool,
}

fn read_test_mapping(
    tree: &GitRevisionTree,
    path: &str,
) -> Result<BTreeMap<String, TestMappingEntry>> {
    if !tree.entries().contains_key(path) {
        return Ok(Default::default());
    }
    serde_json::from_slice(&tree.read(path)?)
        .with_context(|| format!("read test job mapping {path} for repair classification"))
}

pub(super) use seeddesk_workflow::raw_diff::parse_raw_diff_paths;
