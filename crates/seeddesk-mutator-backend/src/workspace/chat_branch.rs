//! Where a chat's worktree stands against the chat's own branch.
//!
//! Every gate, offer and report measures the chat's recorded branch, so a
//! worktree is expected to stay on it. An agent can still move it with
//! ordinary Git: a side branch it made, or a detached commit. Taking such a
//! chat up again must not strand it, so only a branch outside the chat's own
//! `mutator/<identity>/` namespace refuses a start. The chat's own refs are its
//! own work, while any other branch may be another chat's or canonical's.

use super::git::ChatGit;
use super::model::{ChatWorkspace, SEEDDESK_REPOSITORY_NAME};
use crate::ChatStartupRefusalReason;
use anyhow::{Context, Result};
use std::{fs, io, path::Path};

/// Git operations that leave the worktree mid-way, during which HEAD must not
/// be moved: a rebase works on a detached HEAD, and a merge or pick would
/// conclude on the wrong branch.
const OPERATION_MARKERS: [&str; 8] = [
    "MERGE_HEAD",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "sequencer",
    "rebase-merge",
    "rebase-apply",
    "BISECT_START",
    "index.lock",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckoutDeparture {
    /// The repository the worktree belongs to: `SeedDesk` or an asset
    /// repository's name.
    pub repository: String,
    /// The branch HEAD names, short form, or `None` for a detached HEAD.
    pub current: Option<String>,
    pub head_oid: String,
    pub chat_branch: String,
    /// HEAD names a branch outside the chat's own namespace.
    pub foreign: bool,
    /// Mutator put HEAD back on the chat's branch while taking the chat up.
    pub returned: bool,
}

impl CheckoutDeparture {
    fn place(&self) -> String {
        match &self.current {
            Some(branch) => format!("branch {branch}"),
            None => format!("a detached HEAD at {}", crate::short_oid(&self.head_oid)),
        }
    }

    /// A key that changes whenever the departure does, so one standing
    /// departure is reported once.
    pub fn key(&self) -> String {
        format!(
            "{}:{}:{}:{}",
            self.repository,
            self.current.as_deref().unwrap_or(""),
            self.head_oid,
            self.returned
        )
    }

    pub fn sentence(&self) -> String {
        let place = self.place();
        let repository = &self.repository;
        let chat_branch = &self.chat_branch;
        if self.returned {
            return format!(
                "This chat's {repository} worktree was on {place} instead of the chat's branch \
                 {chat_branch}. Both name the same commit, so Mutator put the worktree back on \
                 {chat_branch}; no file changed, and {place} is still there."
            );
        }
        let restart = if self.foreign {
            format!(
                " It is not one of this chat's own branches, so a SeedDesk restart cannot take \
                 this chat up again until the worktree is back on {chat_branch}."
            )
        } else {
            String::new()
        };
        format!(
            "This chat's {repository} worktree is on {place}, not on the chat's branch \
             {chat_branch}.{restart} Gates, offers and reports measure {chat_branch}, so they \
             refuse or miss this work until the worktree is back on it: bring the work onto \
             {chat_branch} (for example `git switch {chat_branch}` and merge or cherry-pick it), \
             and keep side work in another worktree or in plain refs made with `git branch` or \
             `git commit-tree`."
        )
    }
}

pub fn chat_head_departure(
    git: &ChatGit,
    repository: &str,
    identity: &str,
    chat_branch: &str,
) -> Result<Option<CheckoutDeparture>> {
    // Use `symbolic-ref` so unborn branches (empty asset repos) succeed and only detached HEAD
    // fails.
    let read = git.output(
        git.tree().symbolic_ref(&["--quiet", "HEAD"]),
        "read which branch the chat's worktree has checked out",
    )?;
    let reference = match read.status.code() {
        Some(0) => Some(String::from_utf8_lossy(&read.stdout).trim().to_owned()),
        Some(1) => None,
        _ => anyhow::bail!(
            "read which branch the chat's worktree has checked out failed with {}: {}",
            read.status,
            String::from_utf8_lossy(&read.stderr).trim()
        ),
    };
    let (current, foreign) = match reference {
        None => (None, false),
        Some(reference) => {
            let branch = reference.strip_prefix("refs/heads/").unwrap_or(&reference);
            if branch == chat_branch {
                return Ok(None);
            }
            let own = reference.starts_with("refs/heads/")
                && branch.starts_with(&format!("mutator/{identity}/"));
            (Some(branch.to_owned()), !own)
        }
    };
    let head_oid = git.head()?;
    Ok(Some(CheckoutDeparture {
        repository: repository.to_owned(),
        current,
        head_oid,
        chat_branch: chat_branch.to_owned(),
        foreign,
        returned: false,
    }))
}

/// Refuses startup with `WorkspaceMoved` if HEAD is on a branch outside the chat's namespace
/// (preventing writable access to another chat's or canonical's branch); detached HEADs and own
/// branches pass to `return_chat_checkouts`.
pub fn require_own_chat_head(
    git: &ChatGit,
    repository: &str,
    identity: &str,
    chat_branch: &str,
) -> Result<()> {
    let path = git.tree().worktree_path();
    match chat_head_departure(git, repository, identity, chat_branch)? {
        Some(departure) if departure.foreign => Err(anyhow::Error::new(
            ChatStartupRefusalReason::WorkspaceMoved,
        )
        .context(format!(
            "the chat's {repository} worktree {} is on branch {}, which is not one of this \
             chat's branches (mutator/{identity}/…); its branch is {chat_branch}",
            path.display(),
            departure.current.as_deref().unwrap_or("HEAD"),
        ))),
        _ => Ok(()),
    }
}

/// Returns departed worktrees to the chat's branch only when HEAD already points to its tip with no
/// Git operation active, avoiding file/index changes or disrupting restarted focused commands.
pub fn return_chat_checkouts(workspace: &ChatWorkspace) -> Result<Vec<CheckoutDeparture>> {
    let mut departures = Vec::new();
    for (git, repository) in workspace_checkouts(workspace)? {
        let Some(mut departure) =
            chat_head_departure(&git, repository, &workspace.identity, &workspace.branch)?
        else {
            continue;
        };
        if !departure.foreign && returnable(&git, &departure)? {
            let branch_reference = format!("refs/heads/{}", departure.chat_branch);
            let returned = git.succeeds(
                git.tree().set_symbolic_ref(
                    &branch_reference,
                    "Mutator: return the chat's worktree to its branch",
                ),
                "put the chat's worktree back on its branch",
            )?;
            anyhow::ensure!(
                returned,
                "Git did not put the chat's worktree back on {}",
                departure.chat_branch
            );
            departure.returned = true;
        }
        departures.push(departure);
    }
    Ok(departures)
}

fn returnable(git: &ChatGit, departure: &CheckoutDeparture) -> Result<bool> {
    let tip = super::git::repository_stdout(
        git.repository().rev_parse(&[
            "--verify",
            "--quiet",
            &format!("refs/heads/{}^{{commit}}", departure.chat_branch),
        ]),
        "read the tip of the chat's branch",
    )
    .ok();
    if tip.as_deref().map(str::trim) != Some(departure.head_oid.as_str()) {
        return Ok(false);
    }
    Ok(!operation_under_way(git)?)
}

fn workspace_checkouts(workspace: &ChatWorkspace) -> Result<Vec<(ChatGit, &str)>> {
    let mut checkouts = Vec::new();
    if workspace.has_worktree() {
        checkouts.push((workspace.chat_git()?, SEEDDESK_REPOSITORY_NAME));
    }
    for worktree in &workspace.app_worktrees {
        checkouts.push((
            workspace.app_git_places(worktree)?.open()?,
            worktree.repository.as_str(),
        ));
    }
    Ok(checkouts)
}

fn operation_under_way(git: &ChatGit) -> Result<bool> {
    let git_directory: &Path = git.tree().private_path();
    for marker in OPERATION_MARKERS {
        match fs::symlink_metadata(git_directory.join(marker)) {
            Ok(_) => return Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("inspect the chat worktree's Git operation state {marker}")
                })
            }
        }
    }
    Ok(false)
}

/// Every one of `workspace`'s open worktrees that stands away from the
/// chat's branch. This only reads.
pub fn chat_checkout_departures(workspace: &ChatWorkspace) -> Result<Vec<CheckoutDeparture>> {
    let mut departures = Vec::new();
    for (git, repository) in workspace_checkouts(workspace)? {
        departures.extend(chat_head_departure(
            &git,
            repository,
            &workspace.identity,
            &workspace.branch,
        )?);
    }
    Ok(departures)
}

/// The refusal an acceptance or a Flake Gate answers with while any of the
/// chat's worktrees is away from its branch: the commit it would accept is
/// not the one its offer and its report measure.
pub fn require_chat_checkouts_on_branch(workspace: &ChatWorkspace) -> Result<()> {
    let departures = chat_checkout_departures(workspace)?;
    if departures.is_empty() {
        return Ok(());
    }
    anyhow::bail!(
        "This gate did not start. {}",
        departures
            .iter()
            .map(CheckoutDeparture::sentence)
            .collect::<Vec<_>>()
            .join(" ")
    )
}
