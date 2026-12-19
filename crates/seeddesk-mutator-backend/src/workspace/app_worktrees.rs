//! A workspace chat's worktrees in the asset repositories the person configured.
//!
//! The person lists Git repositories of SeedDesk apps on the Asset Repositories page of
//! Settings, and the Mutator's guardian keeps one clone of each
//! (`crate::asset_repositories`, `docs/agents/reference/ASSET_REPOSITORIES.md`). A workspace chat
//! opens a worktree in one of them the way it opens its SeedDesk worktree: on
//! the `open_worktree` tool, by the repository's configured name, at
//! `<workspace>/<name>/`, on the chat's own branch `mutator/<identity>/chat-N`,
//! which lives in that repository's clone. The branch starts at the clone's
//! committed branch tip, or, for a child whose parent has a branch there,
//! that parent's tip. The starting branch is also the base its work is
//! measured from; a repository that has no commit yet gives the chat an
//! orphan branch instead, recorded with the null commit as its start and base.
//!
//! The worktree is attached by hand to a private Git directory in the clone,
//! `.git/worktrees/chat-<n>-<identity>`, as the SeedDesk worktree is attached
//! to one in the common Git directory, and for the same reason: the agent's
//! sandbox binds that directory writable when the agent starts, before the
//! worktree may exist. So whenever a workspace chat's agent starts, every
//! configured clone gets that reservation and the chat's branch reference and
//! reflog directories ([`ChatWorkspace::prepare_asset_repository_sandbox`]).
//! A running sandbox's mounts cannot change, so a worktree opened in a
//! repository configured while the agent runs makes its chat host restart
//! that agent on the same conversation, in a sandbox that shows the clone
//! (`host/runtime/portals/worktree_opening.rs`).
//!
//! A chat holds the clone of every repository it opened a worktree in with a
//! `chat_worktree` hold, from before it creates anything there until its
//! archived workspace is removed, so taking the repository out of the
//! configuration never retires a clone a chat still works in.
//!
//! Which repositories exist is the person's configuration on this machine,
//! read here when it is needed; nothing in SeedDesk's tree names one.

use super::directory::{attach_linked_worktree, LinkedWorktree};
use super::git::{checkout_git_stdout, existing_commit, retain_chat_branch_reflogs};
use super::model::{ChatWorkspace, WorkspaceLayout, SEEDDESK_REPOSITORY_NAME};
use super::paths::{
    anchor_sandbox_bind_directory, create_or_verify_real_subdirectory, require_real_directory,
    require_real_subdirectory,
};
use crate::{diagnostic_line, now_unix_ms, short_oid, ChatStartupRefusalReason};
use anyhow::{bail, ensure, Context, Result};
use seeddesk_asset_repositories::{
    chat_worktrees, configuration,
    holds::{self, Binding, HoldKind, HoldOutcome},
    host_input, HostInput, HostRepository, Locations, RepositoryName,
};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    process::Stdio,
};

/// Asset Repositories configuration and store for this Mutator. Unsealed tests read none so they
/// never see the user's repositories; only sealed tests or their child processes read from a
/// test-filled home.
pub fn asset_repository_locations() -> Option<Locations> {
    #[cfg(any(test, feature = "test-support"))]
    {
        if !crate::is_sealed_test_process() {
            return None;
        }
        if let Some(home) = ASSET_REPOSITORY_HOME_FOR_TEST.get() {
            return Some(Locations::under_home(home));
        }
    }
    Locations::of_this_user().ok()
}

#[cfg(any(test, feature = "test-support"))]
static ASSET_REPOSITORY_HOME_FOR_TEST: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Make this sealed test process read the asset repositories under `home`,
/// the home its chat hosts run with, as a window shares its hosts' home.
#[cfg(any(test, feature = "test-support"))]
pub fn read_asset_repositories_under_for_test(home: &Path) {
    assert!(
        crate::is_sealed_test_process(),
        "only a sealed test reads asset repositories"
    );
    ASSET_REPOSITORY_HOME_FOR_TEST
        .set(home.to_owned())
        .expect("a test names its asset repository home once");
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetRepository {
    pub name: RepositoryName,
    /// The clone the guardian keeps, which agents read but never change.
    pub clone: PathBuf,
}

impl AssetRepository {
    fn at(locations: &Locations, name: RepositoryName) -> Self {
        Self {
            clone: locations.clone_directory(&name),
            name,
        }
    }

    /// The clone's own Git directory, which holds every chat's branch in it.
    pub fn git_directory(&self) -> PathBuf {
        self.clone.join(".git")
    }

    /// Whether the clone exists to work in: the guardian makes it in staging
    /// and renames it here whole, so a directory holding `.git` is finished.
    pub fn cloned(&self) -> bool {
        fs::symlink_metadata(self.git_directory())
            .is_ok_and(|metadata| metadata.file_type().is_dir())
    }

    pub fn instructions(&self) -> Option<PathBuf> {
        let path = self.clone.join("AGENTS.md");
        fs::symlink_metadata(&path)
            .is_ok_and(|metadata| metadata.file_type().is_file())
            .then_some(path)
    }
}

/// Co-developed asset repositories in configured order, excluding external ones. Returns empty on
/// an unreadable config so chats never guess past the Asset Repositories error.
pub fn configured_asset_repositories(locations: &Locations) -> Vec<AssetRepository> {
    match configuration::read(locations) {
        Ok(configuration) => configuration
            .repositories
            .into_iter()
            .filter(|entry| entry.trust.is_co_dev())
            .map(|entry| AssetRepository::at(locations, entry.name))
            .collect(),
        Err(error) => {
            let _ = diagnostic_line(format!(
                "mutator_asset_repositories_configuration_unreadable error={:?}\n",
                error.to_string()
            ));
            Vec::new()
        }
    }
}

/// Resolves `requested` case-insensitively among configured co-dev repositories or already-recorded
/// worktrees, keeping existing worktrees usable after removal or trust change to external.
pub fn resolve_asset_repository(
    locations: &Locations,
    requested: &str,
    recorded: &crate::ChatWorktrees,
) -> Result<AssetRepository> {
    let wanted = requested.to_ascii_lowercase();
    if let Some(repository) = configured_asset_repositories(locations)
        .into_iter()
        .find(|repository| repository.name.as_str() == wanted)
    {
        return Ok(repository);
    }
    if let Some(record) = recorded
        .worktrees
        .iter()
        .find(|record| record.repository == wanted)
    {
        let name = RepositoryName::parse(&record.repository)
            .context("this chat's worktree record names an invalid asset repository")?;
        return Ok(AssetRepository::at(locations, name));
    }
    if configuration::read(locations).is_ok_and(|configuration| {
        configuration
            .repositories
            .iter()
            .any(|entry| entry.name.as_str() == wanted && entry.trust.is_external())
    }) {
        bail!(
            "{requested} is an external asset repository, so this chat cannot open a worktree in \
             it. Change its trust to co-developed on the Asset Repositories page in Settings first \
             if you want chats to work in it"
        );
    }
    let configured = configured_asset_repositories(locations)
        .into_iter()
        .map(|repository| repository.name.to_string())
        .collect::<Vec<_>>();
    if configured.is_empty() {
        bail!(
            "{requested} is not a repository this chat can open a worktree in. The person has \
             configured no co-developed asset repositories, so {SEEDDESK_REPOSITORY_NAME} is the only one"
        );
    }
    bail!(
        "{requested} is not a repository this chat can open a worktree in. It can open one in \
         {SEEDDESK_REPOSITORY_NAME}, or in the asset repositories the person configured: {}",
        configured.join(", ")
    )
}

/// The commit a record names for a branch that had no commit to start on.
pub fn is_unborn_start(oid: &str) -> bool {
    !oid.is_empty() && oid.bytes().all(|byte| byte == b'0')
}

/// The null commit in the object format of the repository at `clone`.
fn unborn_start(clone: &Path) -> Result<String> {
    let format = checkout_git_stdout(
        clone,
        &["rev-parse", "--show-object-format"],
        "read the asset repository's object format",
    )?;
    Ok(match format.trim() {
        "sha256" => "0".repeat(64),
        _ => "0".repeat(40),
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppWorktree {
    /// The repository, by its configured name, which is also the worktree's
    /// directory in the chat's workspace.
    pub repository: String,
    pub path: PathBuf,
    pub clone: PathBuf,
    /// The worktree's private Git directory in the clone.
    pub private_git_directory: PathBuf,
    /// The clone's or parent chat's branch the chat's work goes back to, and
    /// the commit that work is measured from: the null commit for a repository
    /// that had none.
    pub base_branch: String,
    pub base_oid: String,
}

impl AppWorktree {
    /// This worktree, opened for Git to read, as the chat host opens it:
    /// its `.git` must be the pointer the opening wrote.
    pub fn reading_git(&self) -> Result<super::git::ChatGit> {
        let common = self
            .private_git_directory
            .parent()
            .and_then(Path::parent)
            .context("an asset repository worktree's Git directory has no common directory")?;
        let places = super::git::ChatGitPlaces {
            common: common.to_path_buf(),
            private: self.private_git_directory.clone(),
            worktree: self.path.clone(),
            branch: String::new(),
            pointer: ChatWorkspace::workspace_pointers(&self.private_git_directory, &self.path).0,
            lfs: true,
        };
        let opened = places.open()?;
        Ok(super::git::ChatGit::new(
            opened.into_tree(),
            super::git::TreeWrites::None,
        ))
    }

    /// Commit to measure work from: newest common ancestor of `head` and `base_branch` if it
    /// descends from `base_oid`, else `base_oid`, or `None` for an unborn repo with no common
    /// commit.
    pub fn gate_base(&self, head: Option<&str>) -> Result<Option<String>> {
        let recorded = (!is_unborn_start(&self.base_oid)).then(|| self.base_oid.clone());
        let Some(head) = head else {
            return Ok(recorded);
        };
        let repository = self.repository()?;
        let Some(merge_base) =
            super::git::base_branch_merge_base_in(&repository, &self.base_branch, head)?
        else {
            return Ok(recorded);
        };
        match &recorded {
            None => Ok(Some(merge_base)),
            Some(recorded) if recorded == &merge_base => Ok(Some(merge_base)),
            Some(recorded) => {
                let descends = super::git::repository_succeeds(
                    repository.merge_base(&["--is-ancestor", recorded, &merge_base]),
                    "check that the asset repository's branch still descends from this chat's base",
                )?;
                Ok(Some(if descends {
                    merge_base
                } else {
                    recorded.clone()
                }))
            }
        }
    }

    pub fn work(&self) -> Result<AppWorktreeWork> {
        let git = self.reading_git()?;
        let repository = git.repository();
        let head = git.head_if_born()?;
        let base = self.gate_base(head.as_deref())?;
        let commits = match &head {
            None => 0,
            Some(head) => {
                let range = match &base {
                    Some(base) => format!("{base}..{head}"),
                    None => head.clone(),
                };
                super::git::repository_stdout(
                    repository.rev_list(&["--count", &range, "--"]),
                    "count this chat's commits in an asset repository",
                )?
                .trim()
                .parse::<usize>()
                .context("read the number of this chat's commits in an asset repository")?
            }
        };
        let uncommitted = !git
            .stdout(
                git.tree()
                    .status(&["--porcelain=v1", "--untracked-files=all"]),
                "look for this chat's uncommitted work in an asset repository",
            )?
            .trim()
            .is_empty();
        let mut changed_paths = std::collections::BTreeSet::new();
        let mut manual_integration_reasons = Vec::new();
        if !uncommitted {
            if let Some(head) = &head {
                let range_base = match &base {
                    Some(base) => base.clone(),
                    None => empty_tree(repository)?,
                };
                let diff = read_committed_paths(repository, &range_base, head, &self.repository)?;
                changed_paths.extend(diff.paths);
                manual_integration_reasons.extend(diff.non_regular.into_iter().map(|entry| format!("repository {} changes {} from mode {} to {}; non-regular entries require manual integration in {}", self.repository, entry.path, entry.old_mode, entry.new_mode, self.path.display())));
            }
        } else {
            let tracked = match (&base, &head) {
                (Some(base), _) => git.stdout(
                    git.tree()
                        .diff(&["--no-renames", "--name-only", "-z", base, "--"]),
                    "list this chat's changes in an asset repository",
                )?,
                (None, Some(_)) => git.stdout(
                    git.tree().ls_files(&["-z"]),
                    "list files in an asset repository that had none",
                )?,
                (None, None) => String::new(),
            };
            changed_paths.extend(super::git::nul_paths(&tracked).map(ToOwned::to_owned));
        }
        if let (Some(base), Some(head)) = (&base, &head) {
            let canonical = crate::class_canonical_reference(&self.base_branch);
            let merged = seeddesk_workflow::chat_range::merged_in_commits(
                &git,
                base,
                head,
                canonical.as_deref(),
            )?;
            changed_paths = seeddesk_workflow::chat_range::paths_less_merged_in(
                &git,
                base,
                seeddesk_workflow::chat_range::OwnTree::Worktree,
                changed_paths.into_iter().collect(),
                &merged,
            )
            .context("list app changes less the work it merged in")?
            .into_iter()
            .collect();
        }
        let untracked = git.stdout(
            git.tree()
                .ls_files(&["--others", "--exclude-standard", "-z"]),
            "list this chat's new files in an asset repository",
        )?;
        changed_paths.extend(super::git::nul_paths(&untracked).map(ToOwned::to_owned));
        Ok(AppWorktreeWork {
            repository: self.repository.clone(),
            commits,
            uncommitted,
            head_oid: head,
            base_oid: base,
            changed_paths: changed_paths.into_iter().collect(),
            manual_integration_reasons,
            path: self.path.clone(),
            clone: self.clone.clone(),
            base_branch: self.base_branch.clone(),
        })
    }
}

impl AppWorktree {
    /// The clone's common Git directory, where every shared name resolves.
    pub fn repository(&self) -> Result<seeddesk_agent_git::AgentRepository> {
        let common = self
            .private_git_directory
            .parent()
            .and_then(Path::parent)
            .context("an asset repository worktree's Git directory has no common directory")?;
        Ok(seeddesk_agent_git::AgentRepository::open(common)?)
    }
}

pub(super) fn empty_tree(repository: &seeddesk_agent_git::AgentRepository) -> Result<String> {
    let mut command = repository.hash_object(&["-t", "tree", "--stdin"]);
    if let Ok(command) = &mut command {
        command.command_mut().stdin(Stdio::null());
    }
    Ok(
        super::git::repository_stdout(command, "read the empty tree")?
            .trim()
            .to_owned(),
    )
}

fn read_committed_paths(
    repository: &seeddesk_agent_git::AgentRepository,
    base: &str,
    head: &str,
    label: &str,
) -> Result<seeddesk_workflow::raw_diff::RawDiffPaths> {
    let output = super::git::repository_output(
        repository.diff_tree(&["-r", "--raw", "--no-renames", "-z", base, head, "--"]),
        "read this chat's committed asset repository range",
    )?;
    ensure!(
        output.status.success(),
        "read committed range failed with {}",
        output.status
    );
    seeddesk_workflow::raw_diff::inspect_raw_diff_paths(&output.stdout, label)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppWorktreeWork {
    pub repository: String,
    pub commits: usize,
    pub uncommitted: bool,
    pub head_oid: Option<String>,
    pub base_oid: Option<String>,
    /// The repository's paths the chat changed since that base, committed or
    /// not, as the repository names them.
    pub changed_paths: Vec<String>,
    /// Unsafe committed tree metadata, with the
    /// repository and retained worktree needed for manual integration.
    pub manual_integration_reasons: Vec<String>,
    pub path: PathBuf,
    pub clone: PathBuf,
    pub base_branch: String,
}

impl AppWorktreeWork {
    pub fn label(&self) -> String {
        match self.commits {
            1 => format!("{} (1 commit)", self.repository),
            commits => format!("{} ({commits} commits)", self.repository),
        }
    }

    /// The changed paths as the job model and the preview rule name them,
    /// below `app-repositories/<name>/`.
    pub fn composed_paths(&self) -> impl Iterator<Item = String> + '_ {
        self.changed_paths.iter().map(|path| {
            format!(
                "{}/{}/{path}",
                seeddesk_core::repository_apps::REPOSITORIES_DIRECTORY,
                self.repository
            )
        })
    }
}

pub fn committed_app_work(work: &[AppWorktreeWork]) -> Option<String> {
    let committed = work
        .iter()
        .filter(|work| work.commits > 0)
        .map(AppWorktreeWork::label)
        .collect::<Vec<_>>();
    (!committed.is_empty()).then(|| committed.join(", "))
}

pub fn gated_app_work_clause(work: &[AppWorktreeWork]) -> Option<String> {
    committed_app_work(work).map(|committed| format!("with this chat's commits in {committed}"))
}

/// Commit per open asset worktree sorted by repository name (omitting unborn branches). Every
/// acceptance list must use this so start/end comparisons are independent of worktree open order.
pub fn app_heads_by_repository(
    heads: impl IntoIterator<Item = (String, Option<String>)>,
) -> Vec<(String, String)> {
    let mut heads = heads
        .into_iter()
        .filter_map(|(repository, head)| Some((repository, head?)))
        .collect::<Vec<_>>();
    heads.sort();
    heads
}

/// What the sandbox of a workspace chat's agent is shown of the app
/// repositories: every clone read-only, and in each one the narrow Git grants
/// a worktree there needs to commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetRepositorySandbox {
    /// Exact configured clones, without their store metadata.
    pub clones: Vec<PathBuf>,
    pub grants: Vec<AssetRepositoryGrant>,
}

/// The writable paths one clone's Git directory gives a chat: its objects,
/// the chat's private worktree directory, and the directories of the chat's
/// branch reference and reflog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetRepositoryGrant {
    pub repository: String,
    pub objects: PathBuf,
    pub private_git_directory: PathBuf,
    pub branch_ref_parent: PathBuf,
    pub branch_reflog_parent: PathBuf,
    /// The chat's worktree in this repository when it is open as the agent
    /// starts, whose Git pointers stay read-only like SeedDesk's.
    pub worktree: Option<PathBuf>,
}

impl ChatWorkspace {
    /// The asset repositories this chat can work in now: every configured one,
    /// then every one it has a worktree in that the person since removed.
    pub fn asset_repositories(&self, locations: &Locations) -> Vec<AssetRepository> {
        let mut repositories = configured_asset_repositories(locations);
        for worktree in &self.app_worktrees {
            if repositories
                .iter()
                .all(|repository| repository.name.as_str() != worktree.repository)
            {
                if let Ok(name) = RepositoryName::parse(&worktree.repository) {
                    repositories.push(AssetRepository::at(locations, name));
                }
            }
        }
        repositories
    }

    pub fn app_worktree(&self, repository: &str) -> Option<&AppWorktree> {
        self.app_worktrees
            .iter()
            .find(|worktree| worktree.repository == repository)
    }

    pub fn app_worktree_request(
        &self,
        repository: &AssetRepository,
    ) -> Result<crate::ChatWorktreeRecord> {
        app_worktree_request(
            repository,
            self.parent_chat().map(|_| self.base_branch.as_str()),
        )
    }
}

/// Builds a worktree request starting at `parent_branch` if present in `repository`, else the
/// clone's checked-out branch (both branch and commit become its base), or an orphan branch if
/// unborn.
pub fn app_worktree_request(
    repository: &AssetRepository,
    parent_branch: Option<&str>,
) -> Result<crate::ChatWorktreeRecord> {
    ensure!(
        repository.cloned(),
        "{} has no clone yet. The Asset Repositories page in Settings says how its clone is going; \
         ask again once it is ready",
        repository.name
    );
    if let Some(parent_branch) = parent_branch {
        if let Some(start) =
            existing_commit(&repository.clone, &format!("refs/heads/{parent_branch}"))?
        {
            return Ok(crate::ChatWorktreeRecord {
                repository: repository.name.to_string(),
                start_oid: start.clone(),
                base_branch: parent_branch.to_owned(),
                base_oid: start,
                opened: false,
            });
        }
    }
    let base_branch = checkout_git_stdout(
        &repository.clone,
        &["symbolic-ref", "--quiet", "--short", "HEAD"],
        "read the branch the asset repository's clone has checked out",
    )
    .with_context(|| format!("{}'s clone is not on a branch", repository.name))?
    .trim()
    .to_owned();
    let start = match existing_commit(&repository.clone, "HEAD")? {
        Some(start) => start,
        None => unborn_start(&repository.clone)?,
    };
    Ok(crate::ChatWorktreeRecord {
        repository: repository.name.to_string(),
        start_oid: start.clone(),
        base_branch,
        base_oid: start,
        opened: false,
    })
}

/// Requests worktrees for all configured repos whose clones are ready (for a chat's first host to
/// open before starting). Unready clones are skipped and reported rather than failing preparation.
pub fn configured_app_worktree_requests() -> Vec<crate::ChatWorktreeRecord> {
    let Some(locations) = asset_repository_locations() else {
        return Vec::new();
    };
    configured_asset_repositories(&locations)
        .into_iter()
        .filter_map(|repository| match app_worktree_request(&repository, None) {
            Ok(record) => Some(record),
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_app_worktree_request_unavailable repository={} error={:?}\n",
                    repository.name,
                    format!("{error:#}")
                ));
                None
            }
        })
        .collect()
}

impl ChatWorkspace {
    /// Holds the clone before creating anything, then opens or resumes `record`. Missing opened
    /// worktrees restore from the chat's branch (missing branches report lost work, never recreated
    /// from base); interrupted openings finish cleanly.
    pub fn materialize_app_worktree(
        &self,
        locations: &Locations,
        repository: &AssetRepository,
        record: &crate::ChatWorktreeRecord,
    ) -> Result<AppWorktree> {
        ensure!(
            self.layout == WorkspaceLayout::Workspace,
            "this chat was created before workspaces, so its directory is its SeedDesk worktree \
             and it cannot open another. Start a new chat to work in an asset repository"
        );
        ensure!(
            record.repository == repository.name.as_str(),
            "this chat's worktree record does not name {}",
            repository.name
        );
        match holds::hold(
            locations,
            &repository.name,
            HoldKind::ChatWorktree,
            &self.identity,
            Binding::Durable,
            now_unix_ms(),
        )
        .with_context(|| format!("hold {}'s clone for this chat", repository.name))?
        {
            HoldOutcome::Held => {}
            HoldOutcome::NoClone => bail!(
                "{} has no clone. The Asset Repositories page in Settings says how its clone is going",
                repository.name
            ),
        }
        let common = require_real_subdirectory(
            locations.store(),
            &Path::new(repository.name.as_str()).join(".git"),
            "asset repository clone",
        )?;
        let private = Self::reserve_private_git_directory(&common, &self.directory)?;
        let path = self.directory.join(repository.name.as_str());
        let unborn = is_unborn_start(&record.start_oid);
        let branch_reference = format!("refs/heads/{}", self.branch);
        let branch_tip = existing_commit(&repository.clone, &branch_reference)?;
        let target = LinkedWorktree {
            private: &private,
            path: &path,
            branch: &self.branch,
            app: true,
        };
        let pointer_present = fs::symlink_metadata(path.join(".git")).is_ok();
        if record.opened {
            if branch_tip.is_none() && (!unborn || branch_reflog_exists(&common, &self.branch)) {
                return Err(
                    anyhow::Error::new(ChatStartupRefusalReason::BranchGone).context(format!(
                        "this chat's {} worktree cannot come back: its branch {} is gone from \
                         the repository's clone",
                        repository.name, self.branch
                    )),
                );
            }
            if !pointer_present {
                attach_linked_worktree(&target, None, branch_tip.is_some())?;
            }
        } else {
            if unborn {
                ensure!(
                    branch_tip.is_none(),
                    "the chat's branch {} already exists in {}, which had no commit when this \
                     worktree was asked for; it is left as it is",
                    self.branch,
                    repository.name
                );
            } else {
                let start =
                    existing_commit(&repository.clone, &record.start_oid)?.with_context(|| {
                        format!(
                            "{} holds no commit {} to start on",
                            repository.name, record.start_oid
                        )
                    })?;
                match &branch_tip {
                    Some(existing) => ensure!(
                        *existing == start,
                        "the chat's branch {} already exists in {} at {}, not at the commit this \
                         worktree starts on; it is left as it is",
                        self.branch,
                        repository.name,
                        short_oid(existing)
                    ),
                    None => create_chat_branch(&common, &self.branch, &branch_reference, &start)?,
                }
            }
            attach_linked_worktree(
                &target,
                (!unborn).then_some(record.start_oid.as_str()),
                !unborn,
            )?;
        }
        let pointer =
            super::git::read_git_topology_file(&path.join(".git"), "worktree Git pointer")?;
        let (expected, _, _) = Self::workspace_pointers(&private, &path);
        ensure!(
            pointer == expected,
            "{} in this chat's workspace is not this chat's worktree in {}",
            path.display(),
            repository.name
        );
        let places = super::git::ChatGitPlaces {
            common: common.clone(),
            private: private.clone(),
            worktree: path.clone(),
            branch: self.branch.clone(),
            pointer: expected,
            lfs: true,
        };
        super::chat_branch::require_own_chat_head(
            &places.open()?,
            repository.name.as_ref(),
            &self.identity,
            &self.branch,
        )?;
        let _ = diagnostic_line(format!(
            "mutator_app_worktree_ready chat={} repository={} unborn={unborn} opened_before={}\n",
            self.identity, repository.name, record.opened
        ));
        Ok(AppWorktree {
            repository: repository.name.to_string(),
            path,
            clone: repository.clone.clone(),
            private_git_directory: private,
            base_branch: record.base_branch.clone(),
            base_oid: record.base_oid.clone(),
        })
    }

    /// Materializes all `recorded` worktrees before agent startup, returning newly opened records.
    /// Failures are logged and skipped rather than blocking startup since SeedDesk work does not
    /// depend on them.
    pub fn take_up_app_worktrees(
        &mut self,
        recorded: &crate::ChatWorktrees,
    ) -> Vec<crate::ChatWorktreeRecord> {
        let mut newly_opened = Vec::new();
        let app_records = recorded
            .worktrees
            .iter()
            .filter(|record| record.repository != SEEDDESK_REPOSITORY_NAME)
            .collect::<Vec<_>>();
        if app_records.is_empty() || self.layout != WorkspaceLayout::Workspace {
            return newly_opened;
        }
        let Some(locations) = asset_repository_locations() else {
            return newly_opened;
        };
        for record in app_records {
            if self.app_worktree(&record.repository).is_some() {
                continue;
            }
            let outcome = RepositoryName::parse(&record.repository)
                .context("this chat's worktree record names an invalid asset repository")
                .and_then(|name| {
                    self.materialize_app_worktree(
                        &locations,
                        &AssetRepository::at(&locations, name),
                        record,
                    )
                });
            match outcome {
                Ok(worktree) => {
                    if !record.opened {
                        newly_opened.push(crate::ChatWorktreeRecord {
                            opened: true,
                            ..record.clone()
                        });
                    }
                    self.app_worktrees.push(worktree);
                }
                Err(error) => {
                    let _ = diagnostic_line(format!(
                        "mutator_app_worktree_unavailable chat={} repository={} error={:?}\n",
                        self.identity,
                        record.repository,
                        format!("{error:#}")
                    ));
                }
            }
        }
        if let Err(error) = self.write_workspace_files() {
            let _ = diagnostic_line(format!(
                "mutator_workspace_files_unwritten chat={} error={:?}\n",
                self.identity,
                format!("{error:#}")
            ));
        }
        newly_opened
    }

    /// The records a chat created with asset repository worktrees already open
    /// stores before it is published: each started on the commit its new
    /// worktree stands on, or unborn when there is none yet.
    pub fn created_app_worktree_records(&self) -> Result<Vec<crate::ChatWorktreeRecord>> {
        self.app_worktrees
            .iter()
            .map(|worktree| {
                let start = match worktree.reading_git()?.head_if_born()? {
                    Some(start) => start,
                    None => unborn_start(&worktree.clone)?,
                };
                Ok(crate::ChatWorktreeRecord {
                    repository: worktree.repository.clone(),
                    start_oid: start,
                    base_branch: worktree.base_branch.clone(),
                    base_oid: worktree.base_oid.clone(),
                    opened: true,
                })
            })
            .collect()
    }

    pub fn app_worktree_starts(&self) -> Result<Vec<crate::ChatWorktreeRecord>> {
        let opened = self
            .app_worktrees
            .iter()
            .map(|worktree| crate::ChatWorktreeRecord {
                repository: worktree.repository.clone(),
                start_oid: worktree.base_oid.clone(),
                base_branch: worktree.base_branch.clone(),
                base_oid: worktree.base_oid.clone(),
                opened: true,
            })
            .collect::<Vec<_>>();
        app_worktree_starts(&self.branch, &opened)
    }

    pub fn open_app_worktrees_at(&mut self, starts: &[crate::ChatWorktreeRecord]) -> Result<()> {
        if starts.is_empty() {
            return Ok(());
        }
        let store = crate::ChatStore::open(&self.canonical_root)?;
        if let Some(reason) = crate::coordination::quarantine_refusal(&store, &self.identity) {
            bail!(reason);
        }
        let locations = asset_repository_locations()
            .context("this chat's asset repositories cannot be found")?;
        for record in starts {
            let name = RepositoryName::parse(&record.repository)
                .context("an asset repository worktree names an invalid repository")?;
            let worktree = self.materialize_app_worktree(
                &locations,
                &AssetRepository::at(&locations, name),
                record,
            )?;
            self.app_worktrees.push(worktree);
        }
        self.write_workspace_files()
    }

    /// Repositories this workspace chat's agent sandbox can commit in at startup
    /// (`prepare_asset_repository_sandbox`). Recorded at launch because sandbox mounts cannot
    /// change mid-run; later worktrees need an agent restart.
    pub fn committable_asset_repositories(&self) -> BTreeSet<String> {
        if self.layout != WorkspaceLayout::Workspace {
            return BTreeSet::new();
        }
        let Some(locations) = asset_repository_locations() else {
            return BTreeSet::new();
        };
        if require_real_directory(locations.store(), "asset repository store").is_err() {
            return BTreeSet::new();
        }
        self.asset_repositories(&locations)
            .into_iter()
            .filter(AssetRepository::cloned)
            .map(|repository| repository.name.to_string())
            .collect()
    }

    /// Prepares sandbox mounts at agent start: all clones read-only, plus reserved worktree and
    /// anchored branch ref/reflog dirs for workspace chats (pre-workspace chats stay read-only).
    /// Unpreparable clones are skipped without blocking startup.
    pub fn prepare_asset_repository_sandbox(&self) -> Option<AssetRepositorySandbox> {
        let locations = asset_repository_locations()?;
        let store = locations.store().to_path_buf();
        require_real_directory(&store, "asset repository store").ok()?;
        let mut grants = Vec::new();
        let mut clones = Vec::new();
        for repository in self.asset_repositories(&locations) {
            if !repository.cloned() {
                continue;
            }
            clones.push(repository.clone.clone());
            if self.layout != WorkspaceLayout::Workspace {
                continue;
            }
            match self.prepare_asset_repository_grant(&locations, &repository) {
                Ok(grant) => grants.push(grant),
                Err(error) => {
                    let _ = diagnostic_line(format!(
                        "mutator_asset_repository_grant_unavailable chat={} repository={} error={:?}\n",
                        self.identity,
                        repository.name,
                        format!("{error:#}")
                    ));
                }
            }
        }
        Some(AssetRepositorySandbox { clones, grants })
    }

    fn prepare_asset_repository_grant(
        &self,
        locations: &Locations,
        repository: &AssetRepository,
    ) -> Result<AssetRepositoryGrant> {
        let common = require_real_subdirectory(
            locations.store(),
            &Path::new(repository.name.as_str()).join(".git"),
            "asset repository clone",
        )?;
        let objects = require_real_subdirectory(
            &common,
            Path::new("objects"),
            "asset repository object directory",
        )?;
        let private_git_directory = Self::reserve_private_git_directory(&common, &self.directory)?;
        let branch = PathBuf::from(&self.branch);
        let branch_parent = branch
            .parent()
            .context("chat branch reference has no parent")?;
        let branch_ref_parent = create_or_verify_real_subdirectory(
            &common,
            &Path::new("refs/heads").join(branch_parent),
            "chat branch reference directory",
        )?;
        anchor_sandbox_bind_directory(&branch_ref_parent, "chat branch reference directory")?;
        super::git::ensure_branch_keep_lock(&super::HeldDirectory::open(
            &branch_ref_parent,
            "chat branch reference directory",
        )?)?;
        let branch_reflog_parent = create_or_verify_real_subdirectory(
            &common,
            &Path::new("logs/refs/heads").join(branch_parent),
            "chat branch reflog directory",
        )?;
        anchor_sandbox_bind_directory(&branch_reflog_parent, "chat branch reflog directory")?;
        let worktree = self
            .app_worktree(repository.name.as_str())
            .filter(|worktree| worktree.private_git_directory == private_git_directory)
            .map(|worktree| worktree.path.clone());
        Ok(AssetRepositoryGrant {
            repository: repository.name.to_string(),
            objects,
            private_git_directory,
            branch_ref_parent,
            branch_reflog_parent,
            worktree,
        })
    }
}

/// Where a chat's host input lives in the agent's and the build's sandboxes:
/// a directory of the chat host's own, shown read-only, holding
/// [`ASSET_REPOSITORY_HOST_INPUT_FILE`].
pub const APP_REPOSITORY_HOST_INPUT_MOUNT: &str =
    seeddesk_core::locations::APP_REPOSITORY_HOST_INPUT_MOUNT;
pub const ASSET_REPOSITORY_HOST_INPUT_FILE: &str = "host-input.json";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WrittenHostInput {
    pub directory: PathBuf,
    /// Whether the list names any repository. An empty one tells the tools
    /// what no list does — SeedDesk alone — and is written all the same, for
    /// the agent, whose sandbox shows the directory from its start.
    pub names_a_repository: bool,
}

impl ChatWorkspace {
    /// Builds `SEEDDESK_APP_REPOSITORIES` host input: open worktrees use their worktree and
    /// `gate_base`, while other configured repos use their clone as both checkout and base so
    /// SeedDesk changes still trigger their app jobs. Returns `None` if unconfigured.
    pub fn asset_repository_host_input(&self) -> Result<Option<HostInput>> {
        let Some(locations) = asset_repository_locations() else {
            return Ok(None);
        };
        let mut repositories = host_input::configured_clones(&locations).repositories;
        for worktree in &self.app_worktrees {
            let name = RepositoryName::parse(&worktree.repository)
                .context("this chat's worktree names an invalid asset repository")?;
            // A worktree whose branch has no commit yet holds nothing to
            // gate, and a checkout without one is nothing the tools can read.
            let Some(head) = worktree.reading_git()?.head_if_born()? else {
                repositories.retain(|repository| repository.name != name);
                continue;
            };
            let entry = HostRepository {
                name,
                checkout: worktree.path.clone(),
                base: worktree.gate_base(Some(&head))?,
            };
            match repositories
                .iter_mut()
                .find(|repository| repository.name == entry.name)
            {
                Some(repository) => *repository = entry,
                None => repositories.push(entry),
            }
        }
        HostInput::new(repositories)
            .map(Some)
            .context("name this chat's asset repositories to its tools")
    }

    /// Writes `asset_repository_host_input` into the sandbox-mounted input dir (or returns `None`
    /// if unconfigured). Must be rewritten when a worktree opens or its commit moves, since running
    /// agents read this file continuously and unborn repos appear only after their first commit.
    pub fn write_asset_repository_host_input(&self) -> Result<Option<WrittenHostInput>> {
        let directory = self
            .private_state_directory
            .join("app-repository-inputs")
            .join(&self.identity);
        let file = directory.join(ASSET_REPOSITORY_HOST_INPUT_FILE);
        let Some(input) = self.asset_repository_host_input()? else {
            match fs::remove_file(&file) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error).with_context(|| format!("remove {}", file.display()))
                }
            }
            return Ok(None);
        };
        fs::create_dir_all(&directory)
            .with_context(|| format!("create {}", directory.display()))?;
        input
            .write(&file)
            .with_context(|| format!("write {}", file.display()))?;
        Ok(Some(WrittenHostInput {
            directory,
            names_a_repository: !input.repositories.is_empty(),
        }))
    }
}

/// What a gate of a chat holds of the configured repositories' clones while
/// it reads them, so that none it names is retired under it, and what it
/// says about those it leaves out. The holds end when this is dropped.
pub struct AssetRepositoryGateHold {
    locations: Locations,
    clones: host_input::ConfiguredClones,
    holder: String,
}

impl ChatWorkspace {
    pub fn hold_asset_repository_clones(&self) -> Option<AssetRepositoryGateHold> {
        let locations = asset_repository_locations()?;
        let mut clones = host_input::configured_clones(&locations);
        clones.hold(
            &locations,
            &self.identity,
            Binding::ThisProcess,
            now_unix_ms(),
        );
        Some(AssetRepositoryGateHold {
            locations,
            clones,
            holder: self.identity.clone(),
        })
    }
}

impl AssetRepositoryGateHold {
    /// One plain sentence for each configured repository the gate leaves
    /// out, other than those `opened` names, which the gate reads from the
    /// chat's worktree in them instead of their clone.
    pub fn notes(&self, opened: &[AppWorktree]) -> Vec<String> {
        let mut shown = self.clones.clone();
        shown.left_out.retain(|left_out| {
            opened
                .iter()
                .all(|worktree| worktree.repository != left_out.name.as_str())
        });
        shown.notes()
    }
}

impl Drop for AssetRepositoryGateHold {
    fn drop(&mut self) {
        self.clones.release(&self.locations, &self.holder);
    }
}

/// Computes worktree starts for a child/duplicate chat on `branch` from `recorded`: starts at
/// `branch`'s current commit (or unborn) in each open repo, keeping the same base.
pub fn app_worktree_starts(
    branch: &str,
    recorded: &[crate::ChatWorktreeRecord],
) -> Result<Vec<crate::ChatWorktreeRecord>> {
    let opened = recorded
        .iter()
        .filter(|record| record.opened && record.repository != SEEDDESK_REPOSITORY_NAME)
        .collect::<Vec<_>>();
    if opened.is_empty() {
        return Ok(Vec::new());
    }
    let locations =
        asset_repository_locations().context("this chat's asset repositories cannot be found")?;
    opened
        .into_iter()
        .map(|record| {
            let name = RepositoryName::parse(&record.repository)
                .context("this chat's worktree record names an invalid asset repository")?;
            let repository = AssetRepository::at(&locations, name);
            ensure!(
                repository.cloned(),
                "{}'s clone is gone, so a chat cannot start from this chat's work there",
                repository.name
            );
            let start = match existing_commit(&repository.clone, &format!("refs/heads/{branch}"))? {
                Some(start) => start,
                None => unborn_start(&repository.clone)?,
            };
            Ok(crate::ChatWorktreeRecord {
                repository: record.repository.clone(),
                start_oid: start,
                base_branch: record.base_branch.clone(),
                base_oid: record.base_oid.clone(),
                opened: false,
            })
        })
        .collect()
}

/// Starts each repair worktree on the merge manager's integration commit (also its base) on the
/// chat's own branch, targeting the clone's checked-out branch.
pub fn repair_app_worktree_starts(
    repositories: &[seeddesk_workflow::merge_manager_protocol::RepairRepository],
) -> Result<Vec<crate::ChatWorktreeRecord>> {
    if repositories.is_empty() {
        return Ok(Vec::new());
    }
    let locations =
        asset_repository_locations().context("the repair's asset repositories cannot be found")?;
    repositories
        .iter()
        .map(|repository| {
            let name = RepositoryName::parse(&repository.name)
                .context("the repair names an invalid asset repository")?;
            let app = AssetRepository::at(&locations, name);
            ensure!(
                app.cloned(),
                "{}'s clone is gone, so the repair chat cannot work there",
                app.name
            );
            let base_branch = checkout_git_stdout(
                &app.clone,
                &["symbolic-ref", "--quiet", "--short", "HEAD"],
                "read the branch the asset repository's clone has checked out",
            )
            .with_context(|| format!("{}'s clone is not on a branch", app.name))?
            .trim()
            .to_owned();
            let start = match &repository.before_oid {
                Some(oid) => oid.clone(),
                None => unborn_start(&app.clone)?,
            };
            Ok(crate::ChatWorktreeRecord {
                repository: repository.name.clone(),
                start_oid: start.clone(),
                base_branch,
                base_oid: start,
                opened: false,
            })
        })
        .collect()
}

impl ChatWorkspace {
    /// Opens missing repair worktrees (preserving earlier repairs' worktrees) at each repo's repair
    /// commit, restoring archive-cleaned ones from the chat's branch. Records requests in `store`
    /// before creation so interrupted openings resume at the same commit.
    pub fn open_repair_app_worktrees(
        &mut self,
        store: &crate::ChatStore,
        repositories: &[seeddesk_workflow::merge_manager_protocol::RepairRepository],
    ) -> Result<Vec<(String, String)>> {
        let missing = repositories
            .iter()
            .filter(|repository| self.app_worktree(&repository.name).is_none())
            .cloned()
            .collect::<Vec<_>>();
        if missing.is_empty() {
            return Ok(Vec::new());
        }
        ensure!(
            self.layout == WorkspaceLayout::Workspace,
            "this chat was created before workspaces, so it cannot open the worktree the Merge \
             Manager's repair needs in {}. Delete this chat, and the Mutator starts a new one for \
             the repair",
            missing
                .iter()
                .map(|repository| repository.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
        let locations = asset_repository_locations()
            .context("the repair's asset repositories cannot be found")?;
        let recorded = store
            .read_chat_worktrees(&self.identity)
            .context("read which worktrees this chat opened")?;
        let mut opened = Vec::new();
        for start in repair_app_worktree_starts(&missing)? {
            let record = match recorded.repository(&start.repository) {
                Some(existing) if existing.opened || existing.start_oid == start.start_oid => {
                    existing.clone()
                }
                _ => {
                    store
                        .write_chat_worktree(&self.identity, &start)
                        .context("record the worktree the repair needs")?;
                    start
                }
            };
            let name = RepositoryName::parse(&record.repository)
                .context("the repair names an invalid asset repository")?;
            let worktree = self.materialize_app_worktree(
                &locations,
                &AssetRepository::at(&locations, name),
                &record,
            )?;
            if !record.opened {
                store
                    .write_chat_worktree(
                        &self.identity,
                        &crate::ChatWorktreeRecord {
                            opened: true,
                            ..record.clone()
                        },
                    )
                    .context("record the opened worktree")?;
            }
            opened.push((worktree.repository.clone(), record.start_oid.clone()));
            self.app_worktrees.push(worktree);
        }
        if let Err(error) = self.write_workspace_files() {
            let _ = diagnostic_line(format!(
                "mutator_workspace_files_unwritten chat={} error={:?}\n",
                self.identity,
                format!("{error:#}")
            ));
        }
        Ok(opened)
    }
}

/// Checks reflog because an unborn branch has no ref until its first commit, distinguishing unborn
/// from lost branches.
fn branch_reflog_exists(common: &Path, branch: &str) -> bool {
    fs::symlink_metadata(common.join("logs/refs/heads").join(branch))
        .is_ok_and(|metadata| metadata.file_type().is_file())
}

/// Creates the chat's branch in `common` at `start` with a reflog entry (read by the Changes card
/// for its start), running Git confined to the branch's ref and reflog directories.
fn create_chat_branch(
    common: &Path,
    branch: &str,
    branch_reference: &str,
    start: &str,
) -> Result<()> {
    let repository = seeddesk_agent_git::AgentRepository::open(common)?;
    if let Err(error) = retain_chat_branch_reflogs(&repository) {
        let _ = diagnostic_line(format!(
            "mutator_asset_repository_reflog_retention_failed error={error:#}\n"
        ));
    }
    let message = format!("branch: Created from {start}");
    let output = super::git::branch_creation_output(
        &repository,
        branch,
        repository.update_ref(&[
            "--create-reflog",
            "-m",
            &message,
            branch_reference,
            start,
            "",
        ]),
        "create the chat's branch in an asset repository",
    )?;
    ensure!(
        output.status.success(),
        "create the chat's branch {branch_reference} failed with {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

/// Checks if an archived chat may still hold asset-repo state (reserved private Git dir, hold, or
/// SeedDesk-less gate checkout) when its workspace is already gone, defaulting to `true` if
/// unreadable.
pub fn archived_app_worktrees_may_remain(identity: &str, directory: &Path) -> bool {
    // The checkout the chat's gate built in while it had no SeedDesk
    // worktree lies beside the workspace, which the manager does not remove.
    if super::gate_checkout::gate_checkout_remains(directory) {
        return true;
    }
    let Some(locations) = asset_repository_locations() else {
        return false;
    };
    chat_worktrees::archived_chat_may_remain(&locations, identity, directory)
}

/// Never passes agent-writable chat paths to Git; removes worktree files without following
/// symlinks, then deletes private Git dir.
pub fn retire_archived_app_worktrees(
    identity: &str,
    directory: &Path,
    recorded: &crate::ChatWorktrees,
) -> Result<()> {
    let locations = asset_repository_locations();
    let mut worktrees = recorded
        .worktrees
        .iter()
        .filter(|record| record.opened && record.repository != SEEDDESK_REPOSITORY_NAME)
        .map(|record| record.repository.clone())
        .collect::<std::collections::BTreeSet<_>>();
    if let Some(locations) = &locations {
        worktrees.extend(
            chat_worktrees::registered_chat_worktrees(locations, directory)
                .context("find this chat's worktrees in the asset repositories")?
                .into_iter()
                .map(String::from),
        );
    }
    if fs::symlink_metadata(directory).is_ok() {
        for worktree in worktrees {
            seeddesk_workflow::worktree_storage::removal::retire_workspace_entry(
                directory,
                Path::new(&worktree),
            )
            .with_context(|| format!("remove this chat's {worktree} worktree"))?;
        }
    }
    let Some(locations) = locations else {
        return Ok(());
    };
    let failures = chat_worktrees::retire_archived_chat(&locations, identity, directory)
        .context("retire this chat's worktrees and holds in the asset repositories")?;
    for failure in failures {
        let _ = diagnostic_line(format!(
            "mutator_app_worktree_retirement_failed chat={identity} repository={} error={:?}\n",
            failure.repository,
            failure.error.to_string()
        ));
    }
    Ok(())
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_fixtures {
    use super::{asset_repository_locations, AssetRepository};
    use seeddesk_asset_repositories::{
        configuration,
        holds::{self, HoldKind},
        Locations, RepositoryTrust,
    };
    use std::fs;
    use std::path::Path;

    pub struct AssetRepositoryFixture {
        pub(crate) remotes: tempfile::TempDir,
        pub locations: Locations,
    }

    impl AssetRepositoryFixture {
        pub fn new() -> Self {
            Self::at(
                asset_repository_locations()
                    .expect("asset repositories are configured only in a sealed test's home"),
            )
        }

        /// The configuration below `home`: the one a hosted window's chat hosts
        /// and agents run with.
        pub fn under_home(home: &Path) -> Self {
            assert!(
                crate::is_sealed_test_process(),
                "a fixture of a sealed test"
            );
            Self::at(Locations::under_home(home))
        }

        fn at(locations: Locations) -> Self {
            Self {
                remotes: tempfile::tempdir().unwrap(),
                locations,
            }
        }

        pub fn add(&self, name: &str, files: &[(&str, &str)]) -> AssetRepository {
            self.add_with_trust(name, files, RepositoryTrust::CoDev)
        }

        pub fn add_external(&self, name: &str, files: &[(&str, &str)]) -> AssetRepository {
            self.add_with_trust(name, files, RepositoryTrust::External)
        }

        fn add_with_trust(
            &self,
            name: &str,
            files: &[(&str, &str)],
            trust: RepositoryTrust,
        ) -> AssetRepository {
            let remote = self.remotes.path().join(format!("{name}.git"));
            if files.is_empty() {
                git_quietly(
                    self.remotes.path(),
                    &[
                        "init",
                        "-q",
                        "--bare",
                        "-b",
                        "main",
                        remote.to_str().unwrap(),
                    ],
                );
            } else {
                let work = self.remotes.path().join(format!("{name}-work"));
                git_quietly(
                    self.remotes.path(),
                    &["init", "-q", "-b", "main", work.to_str().unwrap()],
                );
                for (path, contents) in files {
                    let path = work.join(path);
                    fs::create_dir_all(path.parent().unwrap()).unwrap();
                    seeddesk_atomic_file::write(&path, contents).unwrap();
                }
                git_quietly(&work, &["add", "-A"]);
                commit_as_agent(&work, "The repository's first apps");
                git_quietly(
                    self.remotes.path(),
                    &[
                        "clone",
                        "-q",
                        "--bare",
                        work.to_str().unwrap(),
                        remote.to_str().unwrap(),
                    ],
                );
            }
            let entry = configuration::add_with_trust(
                &self.locations,
                &format!("file://{}", remote.display()),
                None,
                trust,
            )
            .unwrap();
            assert_eq!(entry.name.as_str(), name);
            crate::asset_repositories::keep_clones(&self.locations, None, crate::now_unix_ms());
            let repository = AssetRepository {
                clone: self.locations.clone_directory(&entry.name),
                name: entry.name,
            };
            assert!(repository.cloned(), "the keeper cloned {name}");
            repository
        }

        pub fn chat_holders(&self, repository: &AssetRepository) -> Vec<String> {
            holds::holds(&self.locations, &repository.name)
                .unwrap()
                .into_iter()
                .filter_map(|hold| hold.record)
                .filter(|record| record.kind == HoldKind::ChatWorktree)
                .map(|record| record.holder)
                .collect()
        }
    }

    impl Default for AssetRepositoryFixture {
        fn default() -> Self {
            Self::new()
        }
    }

    /// Git with no identity or configuration of the machine's.
    pub fn git_quietly(directory: &Path, arguments: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(directory)
            .args([
                "-c",
                "user.name=Agent",
                "-c",
                "user.email=agent@example.invalid",
            ])
            .args(arguments)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {arguments:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    pub fn commit_as_agent(checkout: &Path, message: &str) {
        git_quietly(checkout, &["commit", "-q", "-m", message]);
    }
}
