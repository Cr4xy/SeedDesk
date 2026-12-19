//! Tool portal queue for open_worktree: only the chat host may mutate workspace and records, so the
//! portal queues requests here and waits for the host's reply.

use crate::events::mpsc;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};

use crate::vm_bridge::{VmPortalOutcome, VmPortalReply};

pub const MAX_REPOSITORY_NAME_BYTES: usize = 128;
/// One agent makes one call at a time; a couple cover a mixed chat's handover.
pub const MAX_PENDING_OPENINGS: usize = 2;
/// Opening checks the chat's branch out and copies canonical's accepted
/// runtime beside it when there is one; on a busy host that is minutes.
const OPENING_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// The chat host opens the worktree; it may never answer.
const OPENING_ANSWER: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.worktree_opening_answer");

/// The repository name as the agent gave it, refusing anything that could
/// not name a directory in the chat's workspace.
pub fn normalized_repository_name(raw: &str) -> Result<String> {
    let name = raw.trim();
    ensure!(
        !name.is_empty(),
        "name the repository to open a worktree in"
    );
    ensure!(
        name.len() <= MAX_REPOSITORY_NAME_BYTES,
        "the repository name is longer than {MAX_REPOSITORY_NAME_BYTES} bytes"
    );
    ensure!(
        !name.chars().any(char::is_control)
            && !name.contains('/')
            && name != "."
            && name != ".."
            && !name.starts_with('.'),
        "a repository name is one plain name, such as SeedDesk"
    );
    Ok(name.to_owned())
}

pub fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "repository": {
                "type": "string",
                "minLength": 1,
                "maxLength": MAX_REPOSITORY_NAME_BYTES
            }
        },
        "required": ["repository"],
        "additionalProperties": false
    })
}

#[derive(Debug)]
pub struct WorktreeOpeningRequest {
    pub repository: String,
    pub reply: mpsc::SyncSender<VmPortalReply>,
}

#[derive(Debug)]
pub struct WorktreeOpenings {
    sender: mpsc::SyncSender<WorktreeOpeningRequest>,
    pending: Mutex<mpsc::Receiver<WorktreeOpeningRequest>>,
}

impl Default for WorktreeOpenings {
    fn default() -> Self {
        let (sender, pending) = mpsc::sync_channel(MAX_PENDING_OPENINGS);
        Self {
            sender,
            pending: Mutex::new(pending),
        }
    }
}

impl WorktreeOpenings {
    pub fn submit(&self, repository: &str) -> Result<mpsc::Receiver<VmPortalReply>> {
        let repository = normalized_repository_name(repository)?;
        let (reply, answer) = mpsc::sync_channel(1);
        self.sender
            .try_send(WorktreeOpeningRequest { repository, reply })
            .ok()
            .context("the chat is still opening the worktree asked for before")?;
        Ok(answer)
    }

    pub fn open(&self, repository: &str) -> VmPortalReply {
        let answer = match self.submit(repository) {
            Ok(answer) => answer,
            Err(error) => {
                return VmPortalReply::new(
                    VmPortalOutcome::Refused,
                    format!("No worktree was opened: {error:#}"),
                    json!({"tool": "open_worktree"}),
                )
            }
        };
        let deadline = OPENING_ANSWER.deadline(crate::host_pressure::dilated(OPENING_TIMEOUT));
        let answered = loop {
            match answer.recv_timeout(OPENING_ANSWER.remaining(deadline)) {
                // The wait's own timeout only ends it early; the watchdog decides.
                Err(mpsc::RecvTimeoutError::Timeout) if !OPENING_ANSWER.expired(deadline) => {}
                answered => break answered,
            }
        };
        answered.unwrap_or_else(|_| {
            VmPortalReply::new(
                VmPortalOutcome::Unavailable,
                "Mutator did not confirm the opening. Call open_worktree again: it answers with \
                 the worktree when the earlier call opened it.",
                json!({"tool": "open_worktree"}),
            )
        })
    }

    pub fn take(&self) -> Option<WorktreeOpeningRequest> {
        self.pending.lock().ok()?.try_recv().ok()
    }
}

pub fn opened_reply(
    repository: &str,
    path: &std::path::Path,
    branch: &str,
    base_branch: &str,
    base_oid: &str,
    already: bool,
) -> VmPortalReply {
    let path_text = path.display();
    let message = if already {
        format!(
            "This chat's {repository} worktree is already open at {path_text}, on branch \
             {branch}. Nothing changed."
        )
    } else {
        let start = if crate::parent_chat_of(base_branch).is_some() {
            format!(
                "its parent chat's commit {} on {base_branch}, which is the branch its work goes \
                 to",
                crate::short_oid(base_oid)
            )
        } else {
            format!("canonical's commit {}", crate::short_oid(base_oid))
        };
        format!(
            "Opened this chat's {repository} worktree at {path_text}, on branch {branch}, \
             starting at {start}. Read {path_text}/AGENTS.md completely before you change \
             anything there; work and commit in that worktree, and run make check there or from \
             the workspace."
        )
    };
    VmPortalReply::new(
        VmPortalOutcome::Ok,
        message,
        json!({
            "repository": repository,
            "worktree": path,
            "branch": branch,
            "base_branch": base_branch,
            "base_oid": base_oid,
            "already_open": already,
        }),
    )
}

/// Sandbox mounts are fixed at launch, so newly configured clones require a new sandbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SandboxRefresh {
    /// The running sandbox shows the clone: Git works at once.
    None,
    /// The chat host restarts the agent on this same conversation once its
    /// turn ends, in a sandbox that shows the clone.
    AgentRestart,
    /// A mixed chat starts every model's turn in a fresh sandbox, so Git
    /// works there from its next turn.
    NextTurn,
}

pub fn app_opened_reply(
    worktree: &crate::AppWorktree,
    branch: &str,
    parent: Option<&str>,
    already: bool,
    refresh: SandboxRefresh,
) -> VmPortalReply {
    let repository = &worktree.repository;
    let path_text = worktree.path.display();
    let unborn = crate::is_unborn_start(&worktree.base_oid);
    let mut message = if already {
        format!(
            "This chat's {repository} worktree is already open at {path_text}, on branch \
             {branch}. Nothing changed."
        )
    } else {
        let start = if unborn {
            format!(
                "as a new branch with no commit yet, because {repository} has none: its first \
                 commit starts the repository's history"
            )
        } else if crate::parent_chat_of(&worktree.base_branch).is_some() {
            format!(
                "starting at its parent chat's commit {} on {}",
                crate::short_oid(&worktree.base_oid),
                worktree.base_branch
            )
        } else {
            format!(
                "starting at {}, the commit {repository}'s clone stands on",
                crate::short_oid(&worktree.base_oid)
            )
        };
        let handover = if let Some(parent) = parent {
            format!(
                "Its work goes back to [its parent chat](chat:{parent}), which merges this \
                 chat's branch {branch} in {repository} into its own. Only the root \
                 coordinator's gate and proposal land the combined work."
            )
        } else {
            format!(
                "make check gates your commits in {repository} with the rest of this chat's \
                 work, Try this version previews its changed apps, and once they are merged \
                 the Merge Manager lands and pushes them with this chat's SeedDesk work."
            )
        };
        format!(
            "Opened this chat's {repository} worktree at {path_text}, on branch {branch}, \
             {start}. Read {path_text}/AGENTS.md completely, when the repository has one, before \
             you change anything there; work and commit in that worktree. {handover}"
        )
    };
    let unseen = format!(
        " Git does not work in that worktree yet: {repository} was configured after this agent \
         started, and a running agent's sandbox cannot show a clone added since. Files you write \
         there are kept."
    );
    match refresh {
        SandboxRefresh::None => {}
        SandboxRefresh::AgentRestart => {
            message.push_str(&unseen);
            message.push_str(
                " Finish your current safe step, record any remaining work and end this turn. \
                 Mutator then restarts this agent on this same conversation, in a sandbox that \
                 shows the clone, and tells you to continue; Git works there from then on.",
            );
        }
        SandboxRefresh::NextTurn => {
            message.push_str(&unseen);
            message.push_str(
                " Finish your current safe step, record any remaining work and end this turn. \
                 Every turn of this chat starts in a fresh sandbox, so Git works there from its \
                 next turn.",
            );
        }
    }
    VmPortalReply::new(
        VmPortalOutcome::Ok,
        message,
        json!({
            "repository": repository,
            "worktree": worktree.path,
            "branch": branch,
            "base_branch": worktree.base_branch,
            "base_oid": (!unborn).then_some(&worktree.base_oid),
            "already_open": already,
            "gated": true,
            "git_works_now": refresh == SandboxRefresh::None,
            "agent_restarts": refresh == SandboxRefresh::AgentRestart,
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_repository_name_is_one_plain_name() {
        assert_eq!(
            normalized_repository_name(" SeedDesk ").unwrap(),
            "SeedDesk"
        );
        for refused in ["", "  ", "..", ".", ".hidden", "a/b", "../SeedDesk", "a\nb"] {
            assert!(
                normalized_repository_name(refused).is_err(),
                "{refused:?} must not name a worktree directory"
            );
        }
        assert!(normalized_repository_name(&"x".repeat(MAX_REPOSITORY_NAME_BYTES + 1)).is_err());
    }

    #[test]
    fn a_second_opening_waits_its_turn_and_a_third_is_refused() {
        let openings = WorktreeOpenings::default();
        let _first = openings.submit("SeedDesk").unwrap();
        let _second = openings.submit("SeedDesk").unwrap();
        assert!(openings.submit("SeedDesk").is_err());
        assert_eq!(openings.take().unwrap().repository, "SeedDesk");
    }
}
