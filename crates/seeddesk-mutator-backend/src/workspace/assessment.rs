//! Proposal inspection, preview classification, and hot-reload eligibility.

use anyhow::{bail, Context, Result};
use seeddesk_core::desktop_protocol::{DESKTOP_API_VERSION, DESKTOP_STATE_SCHEMA};
use seeddesk_core::repository_apps::{self, is_markdown_path, PreviewScope};
use seeddesk_workflow::chat_range::{
    merged_in_commits, paths_less_merged_in, GitAnswer, GitReads, OwnTree,
};
use seeddesk_workflow::merge_manager_protocol::forbidden_proposal_input;
use seeddesk_workflow::preview_closure::{
    could_be_a_standing_input, root_code_changes_for_range, standing_closure_changes_between,
    RootCodeChanges, SourceWalkRefusal,
};
use std::{
    collections::{BTreeSet, VecDeque},
    path::Path,
    sync::Mutex,
};

use super::command::{
    bounded_command_output, streaming_command_bytes, MAX_AUXILIARY_COMMAND_STDOUT_BYTES,
};
use super::git::{
    base_branch_merge_base, checkout_git_status, checkout_git_stdout, command_stdout,
    existing_commit, nul_paths, WORKSPACE_GIT_COMMAND_TIMEOUT,
};
use super::model::ChatWorkspace;
use crate::dependency_approvals::{DependencyApprovalLists, FRESHNESS_EXCEPTIONS_OPENING_LINE};

impl ChatWorkspace {
    pub fn inspect(&self) -> Result<WorkspaceAssessment> {
        #[cfg(any(test, feature = "test-support"))]
        inspections::record(&self.path);
        self.validate_git_topology()?;
        let app_work = self.app_work()?;
        if !self.has_worktree() {
            return Ok(self.assess_app_work_alone(app_work));
        }
        // The worktree is read through the helper; commits, which every
        // worktree of the repository shares, are read in the SeedDesk
        // checkout, which no agent can write.
        let git = self.chat_git()?;
        let checkout = self.canonical_root.as_path();
        let head_oid = git.head()?;
        // If canonical history was rewritten and the recorded base commit is gone, fall back to the
        // base branch alone (matching range and gate comparisons).
        let (descends_recorded_base, proposal_base_oid) =
            if existing_commit(checkout, &self.base_oid)?.is_some() {
                let descends = checkout_git_status(
                    checkout,
                    &["merge-base", "--is-ancestor", &self.base_oid, &head_oid],
                    "verify Mutator branch ancestry",
                )?;
                let base = if descends {
                    self.proposal_base_oid(&head_oid)?
                } else {
                    self.base_oid.clone()
                };
                (descends, base)
            } else {
                (
                    true,
                    base_after_a_lost_recorded_base(checkout, &self.base_branch, &head_oid)?,
                )
            };
        let porcelain = git.stdout(
            git.tree()
                .status(&["--porcelain=v1", "-z", "--untracked-files=all"]),
            "inspect Mutator worktree status",
        )?;
        // Ignored files are not inputs: only a modified, staged, or untracked
        // file keeps the chat's work out of its commit.
        let dirty = !porcelain.is_empty();
        let mut changed_paths = BTreeSet::new();
        let tracked = git.streaming_stdout(
            git.tree().diff(&[
                "--no-renames",
                "--name-only",
                "-z",
                &proposal_base_oid,
                "--",
            ]),
            "list Mutator changes from its canonical base",
        )?;
        changed_paths.extend(nul_paths(&tracked).map(ToOwned::to_owned));
        // Only independently accounted canonical/integration work is subtracted,
        // by the rule the merge manager applies to the same range: a path is
        // this chat's own unless its worktree holds it exactly as a side does
        // that changed it itself.
        let canonical = crate::class_canonical_reference(&self.base_branch);
        let merged_in = merged_in_answers().answer(
            checkout,
            &self.common_git_directory,
            &proposal_base_oid,
            &head_oid,
            canonical.as_deref(),
        )?;
        let mut changed_paths = paths_less_merged_in(
            &git,
            &proposal_base_oid,
            OwnTree::Worktree,
            changed_paths.into_iter().collect(),
            &merged_in,
        )
        .context("list Mutator changes less the work it merged in")?
        .into_iter()
        .collect::<BTreeSet<_>>();
        let untracked = git.streaming_stdout(
            git.tree()
                .ls_files(&["--others", "--exclude-standard", "-z"]),
            "list untracked Mutator files",
        )?;
        changed_paths.extend(nul_paths(&untracked).map(ToOwned::to_owned));
        let changed_paths = changed_paths.into_iter().collect::<Vec<_>>();

        let mut eligibility = if !descends_recorded_base {
            HotReloadEligibility::ManualRequired {
                reasons: vec![
                    "the private branch no longer descends from its recorded base".to_owned(),
                ],
            }
        } else {
            classify_hot_reload(
                checkout,
                &proposal_base_oid,
                &head_oid,
                &changed_paths,
                dirty,
            )
        };
        if matches!(
            eligibility,
            HotReloadEligibility::DocumentationOnly
                | HotReloadEligibility::HotReloadable
                | HotReloadEligibility::MergeWithoutPreview { .. }
        ) {
            let unsafe_entries = self.unsafe_hot_reload_tree_entries(&head_oid, &changed_paths)?;
            if !unsafe_entries.is_empty() {
                eligibility = HotReloadEligibility::ManualRequired {
                    reasons: unsafe_entries,
                };
            }
        }
        if matches!(eligibility, HotReloadEligibility::HotReloadable) {
            let candidate = desktop_protocol_compatibility_at(checkout, &head_oid)?;
            let running = DesktopProtocolCompatibility::current();
            if candidate != running {
                eligibility = HotReloadEligibility::PreviewIncompatible { candidate, running };
            }
        }
        let eligibility = without_preview_of_new_admissions(
            with_app_work(eligibility, &app_work),
            Some((checkout, &proposal_base_oid, &head_oid, &changed_paths)),
            &app_work,
            DependencyApprovalLists::of_this_account(),
        );
        let base_advance = count_base_advance(checkout, &head_oid, &self.base_branch);
        let root_code_changes =
            root_code_changes_for_range(checkout, &proposal_base_oid, &head_oid, &changed_paths);
        Ok(WorkspaceAssessment {
            root_code_changes,
            head_oid,
            proposal_base_oid,
            dirty,
            changed_paths,
            eligibility,
            base_advance,
            app_work,
        })
    }

    /// Without a SeedDesk worktree, asset-repo work gates against `super::gate_checkout`'s commit
    /// (moved only by a gate; `None` before the first gate).
    fn assess_app_work_alone(
        &self,
        app_work: Vec<super::app_worktrees::AppWorktreeWork>,
    ) -> WorkspaceAssessment {
        if !app_work
            .iter()
            .any(|work| work.uncommitted || !work.changed_paths.is_empty())
        {
            return WorkspaceAssessment {
                app_work,
                ..WorkspaceAssessment::no_worktree()
            };
        }
        let head_oid = self.gate_checkout_head().unwrap_or_default();
        WorkspaceAssessment {
            root_code_changes: RootCodeChanges::Known { paths: Vec::new() },
            proposal_base_oid: head_oid.clone(),
            head_oid,
            dirty: false,
            changed_paths: Vec::new(),
            // The build stands on canonical's committed state, so only the
            // asset repositories can admit a release here.
            eligibility: without_preview_of_new_admissions(
                with_app_work(HotReloadEligibility::NoWorktree, &app_work),
                None,
                &app_work,
                DependencyApprovalLists::of_this_account(),
            ),
            base_advance: BaseAdvance::Unknown,
            app_work,
        }
    }

    /// What the chat did in each asset repository worktree it has open, sorted
    /// by repository name as every record of that work is. Unreadable work
    /// makes inspection fail rather than certifying a range with it omitted.
    fn app_work(&self) -> Result<Vec<super::app_worktrees::AppWorktreeWork>> {
        let mut work = self
            .app_worktrees
            .iter()
            .map(|worktree| match worktree.work() {
                Ok(work) => Ok(work),
                Err(error) => {
                    let _ = crate::diagnostic_line(format!(
                        "mutator_app_worktree_unreadable chat={} repository={} error={:?}\n",
                        self.identity,
                        worktree.repository,
                        format!("{error:#}")
                    ));
                    Err(error.context(format!("inspect asset repository {}", worktree.repository)))
                }
            })
            .collect::<Result<Vec<_>>>()?;
        work.sort_by(|left, right| left.repository.cmp(&right.repository));
        Ok(work)
    }

    /// Resolve the newest shared commit with the canonical branch; the creation OID stays the
    /// ancestry floor while canonical merges advance this boundary.
    fn proposal_base_oid(&self, head_oid: &str) -> Result<String> {
        proposal_base_oid(
            &self.canonical_root,
            &self.base_branch,
            &self.base_oid,
            head_oid,
        )
    }

    pub fn unsafe_hot_reload_tree_entries(
        &self,
        head_oid: &str,
        changed_paths: &[String],
    ) -> Result<Vec<String>> {
        let mut reasons = Vec::new();
        if changed_paths.is_empty() {
            return Ok(reasons);
        }
        let mut command = seeddesk_agent_git::own_repository_git(&self.canonical_root)?;
        command.args(["ls-tree", "-z", "--full-tree", head_oid, "--"]);
        for path in changed_paths {
            command.arg(format!(":(literal){path}"));
        }
        let output = command_stdout(&mut command, "inspect exact Git tree modes")?;
        let expected = changed_paths
            .iter()
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        let mut seen = BTreeSet::new();
        for record in output.split_terminator('\0') {
            let Some((header, recorded_path)) = record.split_once('\t') else {
                bail!("git ls-tree returned a malformed record");
            };
            let fields = header.split_whitespace().collect::<Vec<_>>();
            if fields.len() != 3 || !expected.contains(recorded_path) || !seen.insert(recorded_path)
            {
                bail!("git ls-tree returned a duplicate or unexpected record for {recorded_path}");
            }
            if !matches!(fields[0], "100644" | "100755") || fields[1] != "blob" {
                reasons.push(format!(
                    "{recorded_path} has Git tree mode {} and type {}; previewable inputs must be regular blobs, never symlinks or gitlinks",
                    fields[0], fields[1]
                ));
            }
        }
        Ok(reasons)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspacePosition {
    /// `None` when HEAD names no commit at all, as on an unborn branch.
    pub head_oid: Option<String>,
    pub dirty: bool,
}

impl ChatWorkspace {
    /// Cheap single-`git status` check for callers with a cached inspection to verify HEAD and
    /// dirty state (modified/staged/untracked, never ignored) have not changed.
    pub fn position(&self) -> Result<WorkspacePosition> {
        WorkspacePosition::of(&self.chat_git()?)
    }
}

impl WorkspacePosition {
    pub fn of(git: &super::git::ChatGit) -> Result<Self> {
        let status = git.stdout(
            git.tree().status(&[
                "--porcelain=v2",
                "--branch",
                "--no-ahead-behind",
                "-z",
                "--untracked-files=all",
            ]),
            "read where the Mutator worktree stands",
        )?;
        Ok(WorkspacePosition::from_porcelain_v2(&status))
    }
}

impl WorkspacePosition {
    /// Only parse `# branch.` headers before the first file entry; later paths may mimic header
    /// prefixes.
    pub fn from_porcelain_v2(status: &str) -> Self {
        let mut head_oid = None;
        let mut dirty = false;
        for record in status.split('\0').filter(|record| !record.is_empty()) {
            match record.strip_prefix("# ") {
                Some(header) if !dirty => {
                    if let Some(oid) = header.strip_prefix("branch.oid ") {
                        head_oid = crate::git_object_id(oid).map(str::to_owned);
                    }
                }
                _ => dirty = true,
            }
        }
        Self { head_oid, dirty }
    }
}

/// Checks only the chat's own SeedDesk and asset worktrees via the Git helper (never agent/user
/// `.git` folders, which archiving preserves); unreadable checkouts count as dirty.
pub fn checkouts_hold_uncommitted_work(common: &Path, directory: &Path) -> bool {
    if directory.as_os_str().is_empty() {
        return false;
    }
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return false,
        Err(_) => return true,
    };
    let locations = super::asset_repository_locations();
    let mut candidates = vec![(directory.to_owned(), Some(common.to_owned()))];
    for entry in entries {
        let Ok(entry) = entry else {
            return true;
        };
        let Ok(file_type) = entry.file_type() else {
            return true;
        };
        if !file_type.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let repository = if name == super::SEEDDESK_REPOSITORY_NAME {
            Some(common.to_owned())
        } else {
            name.to_str()
                .and_then(|name| seeddesk_asset_repositories::RepositoryName::parse(name).ok())
                .and_then(|name| {
                    let locations = locations.as_ref()?;
                    seeddesk_asset_repositories::host_input::configured_clones(locations)
                        .repositories
                        .iter()
                        .any(|entry| entry.name == name)
                        .then(|| locations.clone_directory(&name).join(".git"))
                })
        };
        candidates.push((entry.path(), repository));
    }
    candidates.into_iter().any(|(checkout, repository)| {
        match std::fs::symlink_metadata(checkout.join(".git")) {
            Ok(_) => match repository {
                Some(repository) => super::git::ChatGit::open_for_reading(&repository, &checkout)
                    .and_then(|git| WorkspacePosition::of(&git))
                    .map_or(true, |at| at.dirty),
                None => false,
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(_) => true,
        }
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HotReloadEligibility {
    NoWorktree,
    NoChanges,
    CommitRequired,
    /// Every changed path ends in `.md` and none is compiled into a standing
    /// program. The exact commit needs authoritative
    /// acceptance and can then merge without constructing a live preview.
    DocumentationOnly,
    HotReloadable,
    /// Accepted preview cannot be shown (peer limits, ownership check, or new third-party
    /// admission); still treated as previewable for held-Shift merge untested and restart-free
    /// apply.
    PreviewUnavailable {
        reason: String,
    },
    /// Previewable range whose desktop handshake differs from the connected broker; still
    /// mechanically mergeable. Either merge current base into a stale chat or restart the canonical
    /// broker.
    PreviewIncompatible {
        candidate: DesktopProtocolCompatibility,
        running: DesktopProtocolCompatibility,
    },
    /// Crosses the stable boundary so no preview exists; integrates after explicit approval without
    /// preview and takes effect on the next whole-session restart.
    MergeWithoutPreview {
        stable_paths: Vec<String>,
        /// Why the running classifier could not understand the source.
        source_refusal: Option<String>,
    },
    ManualRequired {
        reasons: Vec<String>,
    },
    InspectionFailed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DesktopProtocolCompatibility {
    pub api_version: u32,
    pub state_schema: u32,
    pub contract_key: Option<seeddesk_core::desktop_contract::ContractKey>,
}

impl DesktopProtocolCompatibility {
    // Generation activation checks the same key and numeric epochs before starting Mutator; the
    // production-source key catches colliding numeric epochs and broker restart replaces all
    // together.
    pub fn current() -> Self {
        Self {
            api_version: DESKTOP_API_VERSION,
            state_schema: DESKTOP_STATE_SCHEMA,
            contract_key: Some(seeddesk_desktop_contract::current()),
        }
    }
}

/// Newest layout first; fallback path supports pre-split branches.
pub(super) const DESKTOP_PROTOCOL_SOURCES: [&str; 2] = [
    "crates/seeddesk-core/src/desktop_protocol.rs",
    "src/desktop_protocol.rs",
];

/// Reads compatibility from committed Git blobs without executing candidate code or building its
/// runtime; legacy or unsupported algorithm declarations yield no acceptable key.
pub fn desktop_protocol_compatibility_at(
    repository: &Path,
    revision: &str,
) -> Result<DesktopProtocolCompatibility> {
    let revision = checkout_git_stdout(
        repository,
        &["rev-parse", "--verify", &format!("{revision}^{{commit}}")],
        "resolve desktop contract revision",
    )?
    .trim()
    .to_owned();
    static ANSWERS: Mutex<VecDeque<(std::path::PathBuf, String, DesktopProtocolCompatibility)>> =
        Mutex::new(VecDeque::new());
    if let Ok(answers) = ANSWERS.lock() {
        if let Some((_, _, answer)) = answers
            .iter()
            .find(|(path, oid, _)| path == repository && oid == &revision)
        {
            return Ok(*answer);
        }
    }
    let mut object = None;
    for path in DESKTOP_PROTOCOL_SOURCES {
        let candidate = format!("{revision}:{path}");
        if checkout_git_status(
            repository,
            &["rev-parse", "--verify", "--quiet", &candidate],
            "find candidate desktop protocol",
        )? {
            object = Some(candidate);
            break;
        }
    }
    let object = object.with_context(|| {
        format!(
            "{revision} holds no desktop protocol at {}",
            DESKTOP_PROTOCOL_SOURCES.join(" or ")
        )
    })?;
    let source = checkout_git_stdout(
        repository,
        &["show", &object],
        "read candidate desktop protocol compatibility",
    )?;
    let contract_key =
        if protocol_u32_constant(&source, "DESKTOP_CONTRACT_ALGORITHM").ok() == Some(6) {
            let identity = committed_contract_identity(repository, &revision)?;
            Some(seeddesk_core::desktop_contract::ContractKey::from_digest(
                identity.key,
            ))
        } else {
            None
        };
    let answer = DesktopProtocolCompatibility {
        api_version: protocol_u32_constant(&source, "DESKTOP_API_VERSION")?,
        state_schema: protocol_u32_constant(&source, "DESKTOP_STATE_SCHEMA")?,
        contract_key,
    };
    // Cache only successful reads of immutable commit OIDs; failures and branch names must stay
    // uncached.
    if let Ok(mut answers) = ANSWERS.lock() {
        if answers.len() == 32 {
            answers.pop_front();
        }
        answers.push_back((repository.to_owned(), revision, answer));
    }
    Ok(answer)
}

pub(super) fn protocol_u32_constant(source: &str, name: &str) -> Result<u32> {
    let prefix = format!("pub const {name}: u32 = ");
    let value = source
        .lines()
        .find_map(|line| line.trim().strip_prefix(&prefix))
        .and_then(|value| value.strip_suffix(';'))
        .with_context(|| format!("candidate desktop protocol does not declare {name}"))?;
    value
        .parse()
        .with_context(|| format!("candidate desktop protocol declares invalid {name} {value:?}"))
}

/// Commits on the target base branch missing from this chat's branch, measuring how much landed
/// work the chat is behind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BaseAdvance {
    Commits(u64),
    /// Count unavailable (e.g., renamed/deleted base branch or detached canonical HEAD); reported
    /// explicitly rather than guessing.
    Unknown,
}

impl BaseAdvance {
    /// Formats the header suffix following `base <branch>@<oid>` (e.g. `3 commits ahead`) so the
    /// ahead branch is unambiguous.
    pub fn summary(self) -> String {
        match self {
            BaseAdvance::Commits(0) => "up to date".to_owned(),
            BaseAdvance::Commits(1) => "1 commit ahead".to_owned(),
            BaseAdvance::Commits(count) => format!("{count} commits ahead"),
            BaseAdvance::Unknown => "distance unknown".to_owned(),
        }
    }
}

/// Derives `revision`'s desktop contract identity from its committed tree identically to the core
/// build script, without building or running candidate code.
pub(crate) fn committed_contract_identity(
    repository: &Path,
    revision: &str,
) -> Result<seeddesk_contract_source::Identity> {
    use seeddesk_workflow::preview_closure::{GitRevisionTree, RevisionTree};
    struct Source(GitRevisionTree);
    impl seeddesk_contract_source::Source for Source {
        fn read(&self, path: &str) -> std::result::Result<Option<Vec<u8>>, String> {
            if !self.0.entries().contains_key(path) {
                return Ok(None);
            }
            self.0
                .read(path)
                .map(Some)
                .map_err(|error| format!("{error:#}"))
        }
    }
    seeddesk_contract_source::derive(&Source(GitRevisionTree::at(repository, revision)?))
        .map_err(anyhow::Error::msg)
}

pub fn count_base_advance(repository: &Path, work: &str, base_branch: &str) -> BaseAdvance {
    let range = format!("{work}..refs/heads/{base_branch}");
    let counted = checkout_git_stdout(
        repository,
        &["rev-list", "--count", &range],
        "count the commits a chat's base branch has landed since",
    );
    match counted.map(|output| output.trim().parse::<u64>()) {
        Ok(Ok(count)) => BaseAdvance::Commits(count),
        Ok(Err(_)) | Err(_) => BaseAdvance::Unknown,
    }
}

/// Host-only checkout Git reader (use `ChatGit` for worktree comparisons); runs bounded commands on
/// Mutator's event loop and shares merge-manager rules.
pub struct CheckoutGit<'a> {
    pub checkout: &'a Path,
}

impl GitReads for CheckoutGit<'_> {
    fn read(&self, arguments: &[&str]) -> Result<GitAnswer> {
        let mut command = seeddesk_agent_git::own_repository_git(self.checkout)?;
        command
            .arg("--no-optional-locks")
            .args(["-c", "diff.autoRefreshIndex=false"])
            .args(arguments);
        let output = streaming_command_bytes(
            &mut command,
            "read this chat's own line of commits",
            WORKSPACE_GIT_COMMAND_TIMEOUT,
        )?;
        Ok(GitAnswer {
            code: output.status.code(),
            stdout: output.stdout,
        })
    }
}

/// Newest commit shared with the target base branch; requires the base branch to descend from
/// `recorded_base_oid` to reject unrelated histories.
pub fn proposal_base_oid(
    worktree: &Path,
    base_branch: &str,
    recorded_base_oid: &str,
    head_oid: &str,
) -> Result<String> {
    if existing_commit(worktree, recorded_base_oid)?.is_none() {
        return base_after_a_lost_recorded_base(worktree, base_branch, head_oid);
    }
    let base_reference = format!("refs/heads/{base_branch}");
    if !checkout_git_status(
        worktree,
        &["rev-parse", "--verify", "--quiet", &base_reference],
        "look for the Mutator proposal's current base branch",
    )? {
        return Ok(recorded_base_oid.to_owned());
    }
    match newest_merge_base_above_floor(worktree, head_oid, &base_reference, recorded_base_oid)? {
        Some(merge_base) => Ok(merge_base),
        None => bail!(
            "the current {base_branch} history no longer descends from this chat's recorded base"
        ),
    }
}

/// In crisscross merges, plain `git merge-base` may pick a base beside `floor`; pick the newest
/// merge-base descending from `floor`.
fn newest_merge_base_above_floor(
    worktree: &Path,
    head_oid: &str,
    base_reference: &str,
    floor: &str,
) -> Result<Option<String>> {
    let mut command = seeddesk_agent_git::own_repository_git(worktree)?;
    command
        .arg("--no-optional-locks")
        .args(["merge-base", "--all", head_oid, base_reference]);
    let output = bounded_command_output(
        &mut command,
        "resolve the current base of the Mutator proposal",
        WORKSPACE_GIT_COMMAND_TIMEOUT,
        MAX_AUXILIARY_COMMAND_STDOUT_BYTES,
    )?;
    let merge_bases = match output.status.code() {
        Some(0) => String::from_utf8(output.stdout)
            .context("git merge-base returned a non-UTF-8 commit")?,
        // Unrelated histories: Git's answer, not its failure.
        Some(1) => return Ok(None),
        _ => bail!(
            "resolve the current base of the Mutator proposal failed with {}",
            output.status
        ),
    };
    for merge_base in merge_bases.lines().map(str::trim) {
        if !merge_base.is_empty()
            && checkout_git_status(
                worktree,
                &["merge-base", "--is-ancestor", floor, merge_base],
                "verify the proposal still descends from its recorded base",
            )?
        {
            return Ok(Some(merge_base.to_owned()));
        }
    }
    Ok(None)
}

/// Fallback base when canonical history was rewritten and `recorded_base_oid` no longer exists;
/// uses the meeting point with `base_branch` (or `None` if gone).
pub fn base_after_a_lost_recorded_base(
    worktree: &Path,
    base_branch: &str,
    head_oid: &str,
) -> Result<String> {
    base_branch_merge_base(worktree, base_branch, head_oid)?.with_context(|| {
        format!(
            "this chat's starting commit is no longer in the repository, and its base branch \
             {base_branch} is gone or shares no history with it, so there is nothing left to \
             measure its work against"
        )
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceAssessment {
    pub root_code_changes: RootCodeChanges,
    pub head_oid: String,
    /// The newest commit shared by this chat and its current base branch.
    /// Merges from the base branch advance this without rewriting the chat's
    /// immutable creation record.
    pub proposal_base_oid: String,
    pub dirty: bool,
    pub changed_paths: Vec<String>,
    pub eligibility: HotReloadEligibility,
    pub base_advance: BaseAdvance,
    /// What the chat did in each asset repository worktree it has open, which
    /// its gate covers, and its proposal names, with its SeedDesk work:
    /// sorted by repository name, whatever order the chat opened them in.
    pub app_work: Vec<super::app_worktrees::AppWorktreeWork>,
}

impl WorkspaceAssessment {
    pub fn uncommitted(&self) -> bool {
        self.dirty || self.app_work.iter().any(|work| work.uncommitted)
    }

    /// Whether the chat has committed in an asset repository, which nothing
    /// merges yet.
    pub fn has_app_commits(&self) -> bool {
        self.app_work.iter().any(|work| work.commits > 0)
    }

    /// Each asset repository worktree's commit, by repository and sorted by
    /// name, as an acceptance records them: the exact set its offers are
    /// bound to.
    pub fn app_heads(&self) -> Vec<(String, String)> {
        super::app_worktrees::app_heads_by_repository(
            self.app_work
                .iter()
                .map(|work| (work.repository.clone(), work.head_oid.clone())),
        )
    }
}

/// Computes preview scope from the chat's changed paths before `make check` starts
/// (standing-program changes force complete generation); bound to the attempt, never parsed from
/// gate output.
pub fn chat_preview_scope(workspace: &ChatWorkspace) -> Result<PreviewScope> {
    let assessment = workspace.inspect()?;
    chat_preview_scope_of(workspace, &assessment)
}

pub fn chat_preview_scope_of(
    workspace: &ChatWorkspace,
    assessment: &WorkspaceAssessment,
) -> Result<PreviewScope> {
    let repositories = assessment
        .app_work
        .iter()
        .map(|work| repository_apps::AssetRepositoryCheckout {
            name: work.repository.clone(),
            checkout: work.path.clone(),
        })
        .collect::<Vec<_>>();
    let mut changed_paths = assessment.changed_paths.clone();
    for work in &assessment.app_work {
        changed_paths.extend(work.composed_paths());
    }
    let preview = repository_apps::classify_preview_with_repositories(
        &workspace.path,
        &repositories,
        &changed_paths,
    )
    .context("classify this chat's preview from its changed paths")?;
    Ok(preview.unless_standing_programs_change(matches!(
        assessment.eligibility,
        HotReloadEligibility::MergeWithoutPreview { .. }
    )))
}

/// Existing repository apps whose payloads the gate stages beside a complete
/// generation. Removed apps have no payload; the separate preview scope still
/// includes their IDs so the broker can suppress their persistent entries.
pub fn repository_apps_beside_generation(
    worktree: &Path,
    app_work: &[super::app_worktrees::AppWorktreeWork],
) -> Result<Vec<String>> {
    Ok(repository_preview_ids(worktree, app_work)?
        .into_iter()
        .filter(|identifier| {
            app_work.iter().any(|work| {
                work.path
                    .join(identifier)
                    .join(repository_apps::APP_MANIFEST)
                    .is_file()
            })
        })
        .collect())
}

/// Every configured repository ID affected by a preview, including removals.
pub fn repository_preview_ids(
    worktree: &Path,
    app_work: &[super::app_worktrees::AppWorktreeWork],
) -> Result<Vec<String>> {
    let repositories = app_work
        .iter()
        .map(|work| repository_apps::AssetRepositoryCheckout {
            name: work.repository.clone(),
            checkout: work.path.clone(),
        })
        .collect::<Vec<_>>();
    let changed_paths = app_work
        .iter()
        .flat_map(super::app_worktrees::AppWorktreeWork::composed_paths)
        .collect::<Vec<_>>();
    if changed_paths.is_empty() {
        return Ok(Vec::new());
    }
    let PreviewScope::Registry {
        application_ids, ..
    } = repository_apps::classify_preview_with_repositories(
        worktree,
        &repositories,
        &changed_paths,
    )
    .context("classify this chat's asset repository work")?
    else {
        return Ok(Vec::new());
    };
    Ok(application_ids
        .into_iter()
        .filter(|identifier| {
            // An existing repository app still replaces SeedDesk's copy.
            if app_work.iter().any(|work| {
                work.path
                    .join(identifier)
                    .join(repository_apps::APP_MANIFEST)
                    .is_file()
            }) {
                return true;
            }
            // Once that repository copy is gone, a move into SeedDesk is
            // generation-only: no scoped tombstone or suppression hides it.
            if worktree
                .join("apps")
                .join(identifier)
                .join(repository_apps::APP_MANIFEST)
                .is_file()
            {
                return false;
            }
            let prefix = format!("{identifier}/");
            app_work.iter().any(|work| {
                work.changed_paths
                    .iter()
                    .any(|path| path.starts_with(&prefix))
            })
        })
        .collect())
}

/// Combines asset-repo work with SeedDesk eligibility: app changes make `NoWorktree`/`NoChanges`
/// previewable (all-Markdown stays `DocumentationOnly`), uncommitted app work blocks offers, and
/// SeedDesk refusals stand.
pub fn with_app_work(
    eligibility: HotReloadEligibility,
    app_work: &[super::app_worktrees::AppWorktreeWork],
) -> HotReloadEligibility {
    let mut reasons = app_work
        .iter()
        .flat_map(|work| work.manual_integration_reasons.iter().cloned())
        .collect::<Vec<_>>();
    if !reasons.is_empty() {
        if let HotReloadEligibility::ManualRequired { reasons: existing } = eligibility {
            reasons.extend(existing);
        }
        return HotReloadEligibility::ManualRequired { reasons };
    }
    let uncommitted = app_work.iter().any(|work| work.uncommitted);
    let changed = app_work
        .iter()
        .flat_map(|work| work.changed_paths.iter())
        .collect::<Vec<_>>();
    if !uncommitted && changed.is_empty() {
        return eligibility;
    }
    match eligibility {
        HotReloadEligibility::NoWorktree
        | HotReloadEligibility::NoChanges
        | HotReloadEligibility::DocumentationOnly
        | HotReloadEligibility::HotReloadable
            if uncommitted =>
        {
            HotReloadEligibility::CommitRequired
        }
        HotReloadEligibility::NoWorktree
        | HotReloadEligibility::NoChanges
        | HotReloadEligibility::DocumentationOnly
            if changed.iter().all(|path| is_markdown_path(path)) =>
        {
            HotReloadEligibility::DocumentationOnly
        }
        HotReloadEligibility::NoWorktree
        | HotReloadEligibility::NoChanges
        | HotReloadEligibility::DocumentationOnly => HotReloadEligibility::HotReloadable,
        other => other,
    }
}

/// SeedDesk's side of a range, for [`without_preview_of_new_admissions`]: the
/// SeedDesk checkout its commits are read in, the range's base and head, and
/// the paths the chat itself changed.
pub type SeedDeskRange<'a> = (&'a Path, &'a str, &'a str, &'a [String]);

/// Disable preview when a range admits unapproved third-party crates, since previews build outside
/// sandboxes.
pub fn without_preview_of_new_admissions(
    eligibility: HotReloadEligibility,
    seeddesk: Option<SeedDeskRange<'_>>,
    app_work: &[super::app_worktrees::AppWorktreeWork],
    lists: DependencyApprovalLists,
) -> HotReloadEligibility {
    if eligibility != HotReloadEligibility::HotReloadable || !lists.any() {
        return eligibility;
    }
    let seeddesk_app_lockfile = seeddesk.is_some_and(|(_, _, _, changed_paths)| {
        changed_paths
            .iter()
            .any(|path| is_seeddesk_app_lockfile(path))
    });
    let repository_lockfile = app_work.iter().any(|work| {
        work.changed_paths
            .iter()
            .any(|path| path == "Cargo.lock" || path.ends_with("/Cargo.lock"))
    });
    if !seeddesk_app_lockfile && !repository_lockfile {
        return eligibility;
    }
    if admits_a_release_awaiting_approval(seeddesk, app_work, lists) {
        HotReloadEligibility::PreviewUnavailable {
            reason: crate::gate::RELEASE_AWAITS_APPROVAL_BEFORE_PREVIEW.to_owned(),
        }
    } else {
        eligibility
    }
}

const FRESHNESS_EXCEPTIONS_SCRIPT: &str = "scripts/dependency_security.py";
const CRATE_AUDITS: &str = "supply-chain/audits.toml";
const ASSET_REPOSITORY_SETTINGS: &str = "seeddesk-app-repository.toml";

/// `apps/<one segment>/Cargo.lock`, the lockfile of one of SeedDesk's own
/// apps, which a preview builds.
fn is_seeddesk_app_lockfile(path: &str) -> bool {
    path.strip_prefix("apps/")
        .and_then(|rest| rest.strip_suffix("/Cargo.lock"))
        .is_some_and(|app| !app.is_empty() && !app.contains('/'))
}

fn admits_a_release_awaiting_approval(
    seeddesk: Option<SeedDeskRange<'_>>,
    app_work: &[super::app_worktrees::AppWorktreeWork],
    lists: DependencyApprovalLists,
) -> bool {
    if let Some((checkout, base, head, changed_paths)) = seeddesk {
        let changed = |path: &str| changed_paths.iter().any(|changed| changed == path);
        let files = CheckoutGit { checkout };
        if lists.young_releases
            && changed(FRESHNESS_EXCEPTIONS_SCRIPT)
            && freshness_exceptions_gain_a_line(
                committed_blob(&files, base, FRESHNESS_EXCEPTIONS_SCRIPT),
                committed_blob(&files, head, FRESHNESS_EXCEPTIONS_SCRIPT),
            )
        {
            return true;
        }
        if lists.unestablished_crates
            && changed(CRATE_AUDITS)
            && file_gains_a_line(&files, Some(base), head, CRATE_AUDITS)
        {
            return true;
        }
    }
    app_work.iter().any(|work| {
        let Some(head) = work.head_oid.as_deref() else {
            return false;
        };
        let changed = |path: &str| work.changed_paths.iter().any(|changed| changed == path);
        let watched = |path: &str, list_present: bool| list_present && changed(path);
        let audits = watched(CRATE_AUDITS, lists.unestablished_crates);
        let settings = watched(ASSET_REPOSITORY_SETTINGS, lists.any());
        if !audits && !settings {
            return false;
        }
        let Ok(repository) = seeddesk_agent_git::AgentRepository::open(&work.clone.join(".git"))
        else {
            return true;
        };
        let files = RepositoryFiles(&repository);
        let base = work.base_oid.as_deref();
        (audits && file_gains_a_line(&files, base, head, CRATE_AUDITS))
            || (settings && file_gains_a_line(&files, base, head, ASSET_REPOSITORY_SETTINGS))
    })
}

/// A committed file's text at one revision: `Some(empty)` when the revision
/// has no such path, `None` when it could not be read.
trait CommittedFiles {
    fn blob(&self, object: &str) -> Option<BoundedRead>;
    fn listing(&self, revision: &str, path: &str) -> Option<BoundedRead>;
}

struct BoundedRead {
    success: bool,
    stdout: Vec<u8>,
}

impl CommittedFiles for CheckoutGit<'_> {
    fn blob(&self, object: &str) -> Option<BoundedRead> {
        self.read(&["cat-file", "blob", object])
            .ok()
            .map(|answer| BoundedRead {
                success: answer.code == Some(0),
                stdout: answer.stdout,
            })
    }

    fn listing(&self, revision: &str, path: &str) -> Option<BoundedRead> {
        self.read(&["ls-tree", "-z", revision, "--", path])
            .ok()
            .map(|answer| BoundedRead {
                success: answer.code == Some(0),
                stdout: answer.stdout,
            })
    }
}

struct RepositoryFiles<'a>(&'a seeddesk_agent_git::AgentRepository);

impl CommittedFiles for RepositoryFiles<'_> {
    fn blob(&self, object: &str) -> Option<BoundedRead> {
        super::git::repository_output(
            self.0.cat_file(&["blob", object]),
            "read a committed asset repository file",
        )
        .ok()
        .map(|output| BoundedRead {
            success: output.status.success(),
            stdout: output.stdout,
        })
    }

    fn listing(&self, revision: &str, path: &str) -> Option<BoundedRead> {
        super::git::repository_output(
            self.0.ls_tree(&["-z", revision, "--", path]),
            "find a committed asset repository file",
        )
        .ok()
        .map(|output| BoundedRead {
            success: output.status.success(),
            stdout: output.stdout,
        })
    }
}

/// Git returns the same error status for missing blobs and read failures; `ls-tree` distinguishes a
/// missing path (empty success).
fn committed_blob(files: &dyn CommittedFiles, revision: &str, path: &str) -> Option<Vec<u8>> {
    let read = files.blob(&format!("{revision}:{path}"))?;
    if read.success {
        return Some(read.stdout);
    }
    let listing = files.listing(revision, path)?;
    (listing.success && listing.stdout.is_empty()).then(Vec::new)
}

/// Whether `path` gains a line from `base` (none: no text) to `head`; a read
/// that fails counts as gaining one.
fn file_gains_a_line(
    files: &dyn CommittedFiles,
    base: Option<&str>,
    head: &str,
    path: &str,
) -> bool {
    let Some(head) = committed_blob(files, head, path) else {
        return true;
    };
    let base = match base {
        Some(base) => match committed_blob(files, base, path) {
            Some(text) => text,
            None => return true,
        },
        None => Vec::new(),
    };
    gains_a_line(&text_lines(&base), &text_lines(&head))
}

/// Whether the list of freshness exceptions gains a line from `base` to
/// `head`. At head, a list that cannot be found by its layout lines counts as
/// gaining one; at base it reads as empty.
fn freshness_exceptions_gain_a_line(base: Option<Vec<u8>>, head: Option<Vec<u8>>) -> bool {
    let Some(base) = base else {
        return true;
    };
    let Some(head) = head else {
        return true;
    };
    let Some(head) = freshness_exceptions_block(&head) else {
        return true;
    };
    let base = freshness_exceptions_block(&base).unwrap_or_default();
    gains_a_line(&base, &head)
}

/// Extracts lines from `FRESHNESS_EXCEPTIONS_OPENING_LINE` through the first `)` line; returns
/// `None` unless the opening line appears once and is closed.
fn freshness_exceptions_block(text: &[u8]) -> Option<Vec<&[u8]>> {
    let lines = text_lines(text);
    let opening = FRESHNESS_EXCEPTIONS_OPENING_LINE.as_bytes();
    let mut openings = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| **line == opening);
    let (start, _) = openings.next()?;
    if openings.next().is_some() {
        return None;
    }
    let end = start + lines[start..].iter().position(|line| *line == b")")?;
    Some(lines[start..=end].to_vec())
}

fn text_lines(text: &[u8]) -> Vec<&[u8]> {
    text.split(|byte| *byte == b'\n').collect()
}

fn gains_a_line(base: &[&[u8]], head: &[&[u8]]) -> bool {
    let significant = |line: &[u8]| {
        let line = line.trim_ascii_start();
        !line.is_empty() && !line.starts_with(b"#")
    };
    let mut surplus = std::collections::BTreeMap::<&[u8], i64>::new();
    for line in head.iter().copied().filter(|line| significant(line)) {
        *surplus.entry(line).or_default() += 1;
    }
    for line in base.iter().copied().filter(|line| significant(line)) {
        *surplus.entry(line).or_default() -= 1;
    }
    surplus.values().any(|count| *count > 0)
}

/// The preview path rule over everything that changed since `base_oid`, with
/// nothing subtracted: what a copied baseline runtime asks before the
/// accepted outputs are composed over it is about every path in between.
pub fn preview_since(workspace: &ChatWorkspace, base_oid: &str) -> Result<PreviewScope> {
    let git = workspace.chat_git()?;
    let tracked = git.stdout(
        git.tree()
            .diff(&["--no-renames", "--name-only", "-z", base_oid, "--"]),
        "list what changed since a copied baseline",
    )?;
    let untracked = git.stdout(
        git.tree()
            .ls_files(&["--others", "--exclude-standard", "-z"]),
        "list untracked Mutator files",
    )?;
    let paths = nul_paths(&tracked)
        .chain(nul_paths(&untracked))
        .map(ToOwned::to_owned)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let preview = repository_apps::classify_preview(&workspace.path, &paths)?;
    if preview == PreviewScope::Bundle
        || !paths
            .iter()
            .any(|path| is_markdown_path(path) && could_be_a_standing_input(path))
    {
        return Ok(preview);
    }
    // Standing programs may embed Markdown, so check standing closure even when preview is
    // DocumentationOnly.
    let head_oid = git.head()?;
    let head_oid = head_oid.as_str();
    let changed = standing_closure_answers().answer(base_oid, head_oid, || {
        standing_closure_changes_between(&workspace.canonical_root, base_oid, head_oid)
    });
    match changed {
        Ok(stable_paths) => Ok(preview.unless_standing_programs_change(!stable_paths.is_empty())),
        Err(error) if error.is::<SourceWalkRefusal>() => Ok(PreviewScope::Bundle),
        Err(error) => Err(error),
    }
}

impl WorkspaceAssessment {
    pub fn no_worktree() -> Self {
        Self {
            head_oid: String::new(),
            proposal_base_oid: String::new(),
            dirty: false,
            changed_paths: Vec::new(),
            root_code_changes: RootCodeChanges::Known { paths: Vec::new() },
            eligibility: HotReloadEligibility::NoWorktree,
            base_advance: BaseAdvance::Unknown,
            app_work: Vec::new(),
        }
    }

    pub fn failed(message: impl Into<String>) -> Self {
        Self {
            head_oid: String::new(),
            proposal_base_oid: String::new(),
            dirty: false,
            changed_paths: Vec::new(),
            root_code_changes: RootCodeChanges::default(),
            eligibility: HotReloadEligibility::InspectionFailed(message.into()),
            base_advance: BaseAdvance::Unknown,
            app_work: Vec::new(),
        }
    }
}

/// Classifies preview eligibility by checking whether `changed_paths` can affect standing binaries
/// (fast path), then comparing broker/controller/daemon closures at both ends.
pub fn classify_hot_reload(
    repository: &Path,
    base_oid: &str,
    head_oid: &str,
    changed_paths: &[String],
    dirty: bool,
) -> HotReloadEligibility {
    if changed_paths.is_empty() {
        return if dirty {
            HotReloadEligibility::CommitRequired
        } else {
            HotReloadEligibility::NoChanges
        };
    }
    if dirty {
        return HotReloadEligibility::CommitRequired;
    }
    let forbidden = changed_paths
        .iter()
        .filter(|path| forbidden_proposal_input(path))
        .cloned()
        .collect::<Vec<_>>();
    if !forbidden.is_empty() {
        return HotReloadEligibility::ManualRequired {
            reasons: forbidden
                .into_iter()
                .map(|path| format!("{path} can never be a proposal input"))
                .collect(),
        };
    }
    // What the range is once nothing it changed is compiled into a standing
    // binary. Markdown can be: a program may embed it like any other file.
    let replaceable = if changed_paths.iter().all(|path| is_markdown_path(path)) {
        HotReloadEligibility::DocumentationOnly
    } else {
        HotReloadEligibility::HotReloadable
    };
    if !changed_paths
        .iter()
        .any(|path| could_be_a_standing_input(path))
    {
        return replaceable;
    }
    // Closure diff covers merged-in work too; intersect with `changed_paths` (`own`) so only this
    // range's own crossing of the stable boundary counts.
    let own = changed_paths.iter().collect::<BTreeSet<_>>();
    match standing_closure_answers().answer(base_oid, head_oid, || {
        standing_closure_changes_between(repository, base_oid, head_oid)
    }) {
        Ok(stable_paths) => {
            let stable_paths = stable_paths
                .into_iter()
                .filter(|path| own.contains(path))
                .collect::<Vec<_>>();
            if stable_paths.is_empty() {
                replaceable
            } else {
                HotReloadEligibility::MergeWithoutPreview {
                    stable_paths,
                    source_refusal: None,
                }
            }
        }
        // A source the running walk cannot understand costs a preview, never
        // a merge: the accepted revision can repair that walk after restart.
        // Repository failures still offer nothing; they establish no range.
        Err(error) if error.is::<SourceWalkRefusal>() => {
            HotReloadEligibility::MergeWithoutPreview {
                stable_paths: Vec::new(),
                source_refusal: Some(format!("{error:#}")),
            }
        }
        Err(error) => HotReloadEligibility::InspectionFailed(format!(
            "decide whether this revision changes the running session: {error:#}"
        )),
    }
}

/// How many standing-closure comparisons this process remembers. A chat host
/// asks about one range at a time and the window about a handful, so this is
/// room for every range still being looked at and for a few it has left.
const REMEMBERED_STANDING_CLOSURE_ANSWERS: usize = 32;

/// Process-lifetime cache of standing-closure diffs keyed by full commit OIDs (saves ~790 `git
/// cat-file` calls / ~1.6 s per refresh); failed comparisons are never cached.
pub struct StandingClosureAnswers {
    answers: Mutex<VecDeque<StandingClosureAnswer>>,
}

struct StandingClosureAnswer {
    base_oid: String,
    head_oid: String,
    stable_paths: Vec<String>,
}

impl StandingClosureAnswers {
    pub const fn new() -> Self {
        Self {
            answers: Mutex::new(VecDeque::new()),
        }
    }

    pub fn answer(
        &self,
        base_oid: &str,
        head_oid: &str,
        compare: impl FnOnce() -> Result<Vec<String>>,
    ) -> Result<Vec<String>> {
        if crate::git_object_id(base_oid).is_none() || crate::git_object_id(head_oid).is_none() {
            return compare();
        }
        if let Ok(answers) = self.answers.lock() {
            if let Some(answer) = answers
                .iter()
                .find(|answer| answer.base_oid == base_oid && answer.head_oid == head_oid)
            {
                return Ok(answer.stable_paths.clone());
            }
        }
        // Run the expensive Git walk outside the lock so concurrent inspections do not block.
        let stable_paths = compare()?;
        if let Ok(mut answers) = self.answers.lock() {
            if !answers
                .iter()
                .any(|answer| answer.base_oid == base_oid && answer.head_oid == head_oid)
            {
                if answers.len() == REMEMBERED_STANDING_CLOSURE_ANSWERS {
                    answers.pop_front();
                }
                answers.push_back(StandingClosureAnswer {
                    base_oid: base_oid.to_owned(),
                    head_oid: head_oid.to_owned(),
                    stable_paths: stable_paths.clone(),
                });
            }
        }
        Ok(stable_paths)
    }
}

/// How many ranges [`MergedInAnswers`] remembers. A chat host inspects one
/// chat, a window a handful, so this only has to outlast the ranges being
/// looked at again.
const REMEMBERED_MERGED_IN_ANSWERS: usize = 32;

/// Caches `merged_in_commits` beside `ReferenceFiles::accounting_state` (checked without spawning
/// Git); never caches if a Git read failed or references moved mid-walk.
struct MergedInAnswers {
    readers: Mutex<std::collections::BTreeMap<std::path::PathBuf, super::ReferenceFiles>>,
    answers: Mutex<VecDeque<MergedInAnswer>>,
}

struct MergedInAnswer {
    worktree: std::path::PathBuf,
    base_oid: String,
    head_oid: String,
    references: String,
    merged_in: Vec<String>,
}

impl MergedInAnswers {
    const fn new() -> Self {
        Self {
            readers: Mutex::new(std::collections::BTreeMap::new()),
            answers: Mutex::new(VecDeque::new()),
        }
    }

    fn references(&self, common: &Path, canonical_reference: Option<&str>) -> Option<String> {
        let mut readers = self.readers.lock().ok()?;
        readers
            .entry(common.to_path_buf())
            .or_insert_with(|| super::ReferenceFiles::new(common, None))
            .accounting_state(canonical_reference)
            .ok()
    }

    fn answer(
        &self,
        worktree: &Path,
        common: &Path,
        base_oid: &str,
        head_oid: &str,
        canonical_reference: Option<&str>,
    ) -> Result<Vec<String>> {
        let git = TroubleSeeingGit {
            git: CheckoutGit { checkout: worktree },
            troubled: std::cell::Cell::new(false),
        };
        let exact =
            crate::git_object_id(base_oid).is_some() && crate::git_object_id(head_oid).is_some();
        let before = exact
            .then(|| self.references(common, canonical_reference))
            .flatten();
        if let (Some(references), Ok(answers)) = (&before, self.answers.lock()) {
            if let Some(answer) = answers.iter().find(|answer| {
                answer.worktree == worktree
                    && answer.base_oid == base_oid
                    && answer.head_oid == head_oid
                    && answer.references == *references
            }) {
                return Ok(answer.merged_in.clone());
            }
        }
        let merged_in = merged_in_commits(&git, base_oid, head_oid, canonical_reference)?;
        let Some(references) = before else {
            return Ok(merged_in);
        };
        if git.troubled.get()
            || self.references(common, canonical_reference) != Some(references.clone())
        {
            return Ok(merged_in);
        }
        if let Ok(mut answers) = self.answers.lock() {
            if answers.len() >= REMEMBERED_MERGED_IN_ANSWERS {
                answers.pop_front();
            }
            answers.push_back(MergedInAnswer {
                worktree: worktree.to_path_buf(),
                base_oid: base_oid.to_owned(),
                head_oid: head_oid.to_owned(),
                references,
                merged_in: merged_in.clone(),
            });
        }
        Ok(merged_in)
    }
}

fn merged_in_answers() -> &'static MergedInAnswers {
    static ANSWERS: MergedInAnswers = MergedInAnswers::new();
    &ANSWERS
}

/// [`CheckoutGit`], noting whether any read could not be answered: a read
/// that failed to run, or a Git that refused it rather than saying no.
struct TroubleSeeingGit<'a> {
    git: CheckoutGit<'a>,
    troubled: std::cell::Cell<bool>,
}

impl GitReads for TroubleSeeingGit<'_> {
    fn read(&self, arguments: &[&str]) -> Result<GitAnswer> {
        let answer = self.git.read(arguments);
        if !matches!(
            &answer,
            Ok(GitAnswer {
                code: Some(0 | 1),
                ..
            })
        ) {
            self.troubled.set(true);
        }
        answer
    }
}

fn standing_closure_answers() -> &'static StandingClosureAnswers {
    static ANSWERS: StandingClosureAnswers = StandingClosureAnswers::new();
    &ANSWERS
}

/// How many times each worktree has been inspected in this test process, so a
/// test can count the inspections one action makes. Keyed by worktree, because
/// tests run side by side and each owns its own.
#[cfg(any(test, feature = "test-support"))]
pub mod inspections {
    use std::{
        collections::BTreeMap,
        path::{Path, PathBuf},
        sync::Mutex,
    };

    static COUNTS: Mutex<BTreeMap<PathBuf, usize>> = Mutex::new(BTreeMap::new());

    pub(super) fn record(worktree: &Path) {
        *COUNTS
            .lock()
            .unwrap()
            .entry(worktree.to_path_buf())
            .or_default() += 1;
    }

    pub fn of(worktree: &Path) -> usize {
        COUNTS.lock().unwrap().get(worktree).copied().unwrap_or(0)
    }
}
