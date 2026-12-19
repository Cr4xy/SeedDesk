//! Small bounded Git command and topology-file helpers.

use anyhow::{bail, ensure, Context, Result};
use seeddesk_agent_git::{own_repository_git, AgentRepository};
use std::{
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

mod chat_git;
mod confined;
pub use chat_git::{
    branch_creation_output, maintenance_output, maintenance_output_with_leases, repository_output,
    repository_stdout, repository_succeeds, ChatGit, TreeWrites,
};
pub use confined::{confined_git_helper_main, ConfinedGit, PlaceAccess, CONFINED_GIT_ARGUMENT};
#[cfg(any(test, feature = "test-support"))]
pub use confined::{landlock_not_offered_for_test, unconfined_git_lines_for_test};
pub use seeddesk_agent_git::{read_git_topology_file, MAX_GIT_TOPOLOGY_FILE_BYTES};

use super::command::{
    bounded_command_output, command_failure, command_stdout_with_timeout,
    quiet_command_status_with_timeout, streaming_command_bytes, streaming_command_bytes_with_input,
    MAX_AUXILIARY_COMMAND_STDOUT_BYTES,
};

// Git may wait for CPU, mount setup and repository I/O while other chats build.
// Bound one command generously; this is not a deadline on an acceptance gate.
pub(super) const WORKSPACE_GIT_COMMAND_TIMEOUT: Duration = Duration::from_secs(120);

pub fn command_stdout(command: &mut Command, description: &str) -> Result<String> {
    command_stdout_with_timeout(command, description, WORKSPACE_GIT_COMMAND_TIMEOUT)
}

fn checkout_git_command(repository: &Path, arguments: &[&str]) -> Result<Command> {
    // Workspace observers run beside merges and provider commands. Git's
    // optional status refresh and diff's separate automatic refresh would
    // turn reads into competing writers. Required mutation locks stay enabled.
    let mut command = own_repository_git(repository)?;
    command
        .arg("--no-optional-locks")
        .args(["-c", "diff.autoRefreshIndex=false"])
        .args(arguments);
    Ok(command)
}

/// The only discovering Git in this crate: runs plain `git -C <directory>` for
/// a command the person started in that folder, in their own terminal or
/// session. Never pass a chat, gate, soak or sweep folder here.
fn working_directory_git_stdout(
    directory: &Path,
    arguments: &[&str],
    description: &str,
) -> Result<String> {
    let mut command = Command::new("git");
    command
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(directory)
        .args(arguments);
    command_stdout(&mut command, description)
}

/// Ask Git in the working directory `directory`, where the person started a
/// CLI command, for its common Git directory. This question starts no program
/// that repository configuration names.
pub(crate) fn working_directory_common_git_directory(directory: &Path) -> Result<String> {
    working_directory_git_stdout(
        directory,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        "ask Git which repository the working directory belongs to",
    )
}

/// Resolve `revision` in the working directory `directory`, asked only for
/// `make sandbox-sweep` in the folder whose Makefile the person just ran.
pub(crate) fn working_directory_revision_commit(
    directory: &Path,
    revision: &str,
) -> Result<String> {
    Ok(working_directory_git_stdout(
        directory,
        &["rev-parse", "--verify", &format!("{revision}^{{commit}}")],
        "resolve the commit to sweep",
    )?
    .trim()
    .to_owned())
}

/// Git in the SeedDesk checkout itself, or another repository no agent can
/// write: never in a chat's worktree, private Git directory, app worktree or
/// gate checkout, which go through [`ChatGit`].
pub fn checkout_git_stdout(
    repository: &Path,
    arguments: &[&str],
    description: &str,
) -> Result<String> {
    command_stdout(
        &mut checkout_git_command(repository, arguments)?,
        description,
    )
}

/// [`checkout_git_stdout`] accumulating stdout with fallible allocation instead of the fixed
/// auxiliary byte ceiling.
pub fn checkout_git_streaming_stdout(
    repository: &Path,
    arguments: &[&str],
    description: &str,
) -> Result<String> {
    let output = streaming_command_bytes(
        &mut checkout_git_command(repository, arguments)?,
        description,
        WORKSPACE_GIT_COMMAND_TIMEOUT,
    )?;
    if !output.status.success() {
        return Err(command_failure(description, &output));
    }
    String::from_utf8(output.stdout).with_context(|| format!("{description} answered non-UTF-8"))
}

pub fn checkout_git_streaming_stdout_with_input(
    repository: &Path,
    arguments: &[&str],
    input: &[u8],
    description: &str,
) -> Result<String> {
    let output = streaming_command_bytes_with_input(
        &mut checkout_git_command(repository, arguments)?,
        description,
        input,
        WORKSPACE_GIT_COMMAND_TIMEOUT,
    )?;
    if !output.status.success() {
        return Err(command_failure(description, &output));
    }
    String::from_utf8(output.stdout).with_context(|| format!("{description} answered non-UTF-8"))
}
pub fn checkout_git_status(
    repository: &Path,
    arguments: &[&str],
    description: &str,
) -> Result<bool> {
    let mut command = checkout_git_command(repository, arguments)?;
    let status = quiet_command_status_with_timeout(
        &mut command,
        description,
        WORKSPACE_GIT_COMMAND_TIMEOUT,
    )?;
    match status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => bail!("{description} failed with {status}"),
    }
}

/// Resolve `oid` in `repository`, returning `None` if absent. Canonical history rewrites can drop a
/// chat's recorded base commit, which otherwise makes Git fail with exit 128 as if the repo were
/// broken.
pub fn existing_commit(repository: &Path, oid: &str) -> Result<Option<String>> {
    let expression = format!("{oid}^{{commit}}");
    if !checkout_git_status(
        repository,
        &["rev-parse", "--verify", "--quiet", &expression],
        "look for a recorded commit",
    )? {
        return Ok(None);
    }
    let resolved = checkout_git_stdout(
        repository,
        &["rev-parse", "--verify", &expression],
        "resolve a recorded commit",
    )?
    .trim()
    .to_owned();
    Ok(Some(resolved))
}

pub fn existing_commit_in(repository: &AgentRepository, oid: &str) -> Result<Option<String>> {
    let expression = format!("{oid}^{{commit}}");
    if !repository_succeeds(
        repository.rev_parse(&["--verify", "--quiet", &expression]),
        "look for a recorded commit",
    )? {
        return Ok(None);
    }
    let resolved = repository_stdout(
        repository.rev_parse(&["--verify", &expression]),
        "resolve a recorded commit",
    )?
    .trim()
    .to_owned();
    Ok(Some(resolved))
}

/// Merge-base of `head` and `base_branch` (`None` if missing or unrelated). Used as the comparison
/// base by `crates/seeddesk-workflow/src/chat_range.rs` and `scripts/gate_plan.py`, and as fallback
/// when a recorded base commit vanishes.
pub fn base_branch_merge_base(
    repository: &Path,
    base_branch: &str,
    head: &str,
) -> Result<Option<String>> {
    let reference = format!("refs/heads/{base_branch}");
    if !checkout_git_status(
        repository,
        &["rev-parse", "--verify", "--quiet", &reference],
        "look for a chat's current base branch",
    )? {
        return Ok(None);
    }
    reference_merge_base(repository, &reference, head)
}

pub fn base_branch_merge_base_in(
    repository: &AgentRepository,
    base_branch: &str,
    head: &str,
) -> Result<Option<String>> {
    let reference = format!("refs/heads/{base_branch}");
    if !repository_succeeds(
        repository.rev_parse(&["--verify", "--quiet", &reference]),
        "look for a chat's current base branch",
    )? {
        return Ok(None);
    }
    reference_merge_base_in(repository, &reference, head)
}

pub fn reference_merge_base(
    repository: &Path,
    reference: &str,
    head: &str,
) -> Result<Option<String>> {
    let mut command = own_repository_git(repository)?;
    command
        .arg("--no-optional-locks")
        .args(["merge-base", head, reference]);
    let output = bounded_command_output(
        &mut command,
        "resolve where a chat meets the history it is measured against",
        WORKSPACE_GIT_COMMAND_TIMEOUT,
        MAX_AUXILIARY_COMMAND_STDOUT_BYTES,
    )?;
    merge_base_answer(output)
}

pub fn reference_merge_base_in(
    repository: &AgentRepository,
    reference: &str,
    head: &str,
) -> Result<Option<String>> {
    let output = repository_output(
        repository.merge_base(&[head, reference]),
        "resolve where a chat meets the history it is measured against",
    )?;
    merge_base_answer(output)
}

fn merge_base_answer(output: super::command::BoundedCommandOutput) -> Result<Option<String>> {
    match output.status.code() {
        Some(0) => {
            let shared = String::from_utf8(output.stdout)
                .context("git merge-base returned a non-UTF-8 commit")?
                .trim()
                .to_owned();
            Ok((!shared.is_empty()).then_some(shared))
        }
        // Unrelated histories: Git's answer, not its failure.
        Some(1) => Ok(None),
        _ => bail!(
            "resolve where a chat meets the history it is measured against failed with {}",
            output.status
        ),
    }
}

/// Ref pattern pinned against Git's 90-day default reflog expiry (triggered by `git gc --auto` on
/// merges/rebases), because reflogs are the only record distinguishing chat-made commits from
/// fast-forwards or rebases.
pub const CHAT_BRANCH_REFLOG_PATTERN: &str = "refs/heads/mutator/*";

/// Pin both expiry keys (so rebased tips stay) and read before writing to avoid unnecessary config
/// lock writes.
pub fn retain_chat_branch_reflogs(repository: &AgentRepository) -> Result<()> {
    for setting in ["reflogExpire", "reflogExpireUnreachable"] {
        let key = format!("gc.{CHAT_BRANCH_REFLOG_PATTERN}.{setting}");
        let current = maintenance_output(
            repository,
            repository.config(&["--get", &key]),
            None,
            "read the chat branch reflog expiry",
        )?;
        let pinned = match current.status.code() {
            Some(0) => String::from_utf8_lossy(&current.stdout).trim() == "never",
            Some(1) => false,
            _ => bail!(
                "read the chat branch reflog expiry failed with {}: {}",
                current.status,
                String::from_utf8_lossy(&current.stderr).trim()
            ),
        };
        if pinned {
            continue;
        }
        let written = maintenance_output(
            repository,
            repository.config(&[&key, "never"]),
            None,
            "pin the chat branch reflog expiry",
        )?;
        ensure!(
            written.status.success(),
            "pin the chat branch reflog expiry failed with {}: {}",
            written.status,
            String::from_utf8_lossy(&written.stderr).trim()
        );
    }
    Ok(())
}

/// Empty .lock sentinel keeps Git from deleting the ref folder on pack-refs (confined Git lacks
/// write access to parent dir); Git ignores *.lock names.
pub const BRANCH_KEEP_LOCK: &str = ".seeddesk-keep.lock";

pub fn ensure_branch_keep_lock(folder: &super::HeldDirectory) -> Result<()> {
    match folder.entry(BRANCH_KEEP_LOCK)? {
        Some(super::EntryKind::File) => return Ok(()),
        Some(_) => folder.remove_file(BRANCH_KEEP_LOCK)?,
        None => {}
    }
    match folder.create_new(BRANCH_KEEP_LOCK, 0o644) {
        Ok(_) => Ok(()),
        // Another opening created it meanwhile.
        Err(_) if folder.entry(BRANCH_KEEP_LOCK)? == Some(super::EntryKind::File) => Ok(()),
        Err(error) => Err(error),
    }
}

/// Host-recorded Git paths for one chat worktree; never trust the worktree's own `.git` pointer
/// files as the source of truth.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatGitPlaces {
    pub common: PathBuf,
    pub private: PathBuf,
    pub worktree: PathBuf,
    pub branch: String,
    /// The worktree's `.git` as it was written when the worktree was made.
    pub pointer: Vec<u8>,
    /// True for app-repository worktrees using SeedDesk's `git-lfs` filter; external repository
    /// clones never enable it.
    pub lfs: bool,
}

impl ChatGitPlaces {
    /// The places of `worktree` as its own Git pointers name them, for a
    /// test that holds only the worktree's path. The chat host takes them
    /// from its records instead ([`super::ChatWorkspace::git_places`]).
    #[cfg(any(test, feature = "test-support"))]
    pub fn from_worktree_pointers(worktree: &Path) -> Result<Self> {
        let read = |arguments: &[&str]| -> Result<String> {
            Ok(crate::tests_prelude::test_git_stdout(worktree, arguments)?
                .trim()
                .to_owned())
        };
        Ok(Self {
            common: PathBuf::from(read(&[
                "rev-parse",
                "--path-format=absolute",
                "--git-common-dir",
            ])?),
            private: PathBuf::from(read(&["rev-parse", "--absolute-git-dir"])?),
            worktree: worktree.to_path_buf(),
            branch: read(&["symbolic-ref", "--short", "HEAD"])?,
            pointer: std::fs::read(worktree.join(".git"))?,
            lfs: false,
        })
    }

    /// Opens (or creates) `refs/heads/mutator/<identity>` (with `BRANCH_KEEP_LOCK`) and
    /// `logs/refs/heads/mutator/<identity>` from `common` without following symlinks, as their
    /// parents are host-only.
    pub fn branch_folders(&self) -> Result<(super::HeldDirectory, super::HeldDirectory)> {
        held_branch_folders(&self.common, &self.branch)
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn chat_git_for_test(worktree: &Path) -> ChatGit {
    ChatGitPlaces::from_worktree_pointers(worktree)
        .and_then(|places| places.open())
        .expect("open a test worktree for Git")
}

impl ChatGitPlaces {
    pub fn open(&self) -> Result<ChatGit> {
        ChatGit::open(self)
    }
}

impl super::ChatWorkspace {
    pub fn chat_git(&self) -> Result<ChatGit> {
        self.git_places().open()
    }

    pub fn agent_repository(&self) -> Result<AgentRepository> {
        Ok(AgentRepository::open(&self.common_git_directory)?)
    }

    pub fn git_places(&self) -> ChatGitPlaces {
        ChatGitPlaces {
            common: self.common_git_directory.clone(),
            private: self.private_git_directory.clone(),
            worktree: self.path.clone(),
            branch: self.branch.clone(),
            pointer: self.worktree_git_pointer.clone(),
            lfs: false,
        }
    }

    /// Where this chat's worktree in an asset repository keeps its Git
    /// state: its private Git directory lies in the clone's common Git
    /// directory, `worktrees/<chat directory>`.
    pub fn app_git_places(&self, app: &super::AppWorktree) -> Result<ChatGitPlaces> {
        let common = app
            .private_git_directory
            .parent()
            .and_then(Path::parent)
            .context("an asset repository worktree's Git directory has no common directory")?;
        Ok(ChatGitPlaces {
            common: common.to_path_buf(),
            private: app.private_git_directory.clone(),
            worktree: app.path.clone(),
            branch: self.branch.clone(),
            pointer: Self::workspace_pointers(&app.private_git_directory, &app.path).0,
            lfs: true,
        })
    }
}

impl super::ChatWorkspace {
    pub fn git_places_for(&self, worktree: &Path) -> Result<ChatGitPlaces> {
        if worktree == self.path {
            return Ok(self.git_places());
        }
        let app = self
            .app_worktrees
            .iter()
            .find(|app| app.path == worktree)
            .with_context(|| {
                format!("{} is not one of this chat's worktrees", worktree.display())
            })?;
        self.app_git_places(app)
    }
}

pub fn held_branch_folders(
    common: &Path,
    branch: &str,
) -> Result<(super::HeldDirectory, super::HeldDirectory)> {
    let parent = Path::new(branch)
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .context("a chat's branch has no folder")?;
    let held = super::HeldDirectory::open(common, "repository Git directory")?;
    let references = held.child(
        Path::new("refs/heads").join(parent),
        super::Create::IfMissing,
    )?;
    ensure_branch_keep_lock(&references)?;
    let reflogs = held.child(
        Path::new("logs/refs/heads").join(parent),
        super::Create::IfMissing,
    )?;
    Ok((references, reflogs))
}

pub fn nul_paths(output: &str) -> impl Iterator<Item = &str> {
    output.split('\0').filter(|path| !path.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A workspace command may run for longer than thirty seconds: it is
    /// given the whole workspace budget, read the moment its deadline is
    /// taken, rather than one that a slow command outlasts.
    #[test]
    fn workspace_command_completion_can_outlast_thirty_seconds() {
        let patience = seeddesk_core::clock::patience::observe();
        let output = command_stdout(
            Command::new("/bin/sh").args(["-c", "printf completed"]),
            "loaded workspace command fixture",
        )
        .unwrap();
        assert_eq!(output, "completed");
        let given = patience.given(super::super::command::BOUNDED_COMMAND);
        assert!(
            !given.is_empty()
                && given.iter().all(|given| {
                    *given >= WORKSPACE_GIT_COMMAND_TIMEOUT && *given > Duration::from_secs(30)
                }),
            "the workspace command was given {given:?}, not the workspace budget"
        );
    }
}
