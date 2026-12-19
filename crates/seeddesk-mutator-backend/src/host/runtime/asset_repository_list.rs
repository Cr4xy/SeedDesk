//! Keep SEEDDESK_APP_REPOSITORIES current while a provider runs via background lock-free git
//! rev-parse on Git ref invalidations (gates and starting providers refresh it themselves).
//! Workspace observation never runs mid-turn, so this discovers repos directly to ensure `make
//! gate-info` includes a repo whose first commit happens mid-turn.

use super::state::ChatHostRuntime;
use crate::diagnostic_line;
use crate::events::mpsc::{self, Receiver, SyncSender};
use crate::AppWorktree;
use anyhow::Result;
use std::{thread, time::Instant};

/// Each opened app worktree.
type OpenedWorktrees = Vec<AppWorktree>;
/// Each opened app worktree's commit, `None` while its branch has none.
type OpenedHeads = Vec<(String, Option<String>)>;

pub struct AppHeadsReading {
    worktrees: OpenedWorktrees,
    heads: Result<OpenedHeads>,
}

pub struct AssetRepositoryListFollow {
    sender: SyncSender<AppHeadsReading>,
    receiver: Receiver<AppHeadsReading>,
    reading: bool,
    dirty: bool,
    next_reading: Instant,
    /// The commits the list was last written for.
    written_for: Option<OpenedHeads>,
}

impl AssetRepositoryListFollow {
    pub fn invalidate(&mut self) {
        self.dirty = true;
        self.next_reading = seeddesk_core::clock::behaviour();
    }
    pub fn deadline(&self) -> Option<Instant> {
        (self.dirty && !self.reading).then_some(self.next_reading)
    }
    pub fn new() -> Self {
        let (sender, receiver) = mpsc::sync_channel(1);
        Self {
            sender,
            receiver,
            reading: false,
            dirty: true,
            next_reading: seeddesk_core::clock::behaviour(),
            written_for: None,
        }
    }
}

impl Default for AssetRepositoryListFollow {
    fn default() -> Self {
        Self::new()
    }
}

fn read_heads(worktrees: &OpenedWorktrees) -> Result<OpenedHeads> {
    worktrees
        .iter()
        .map(|worktree| {
            Ok((
                worktree.repository.clone(),
                worktree.reading_git()?.head_if_born()?,
            ))
        })
        .collect()
}

impl ChatHostRuntime {
    /// Take the last reading of the opened worktrees' commits, write the
    /// list again when one moved, and start the next reading when it is due.
    pub(in crate::host::runtime) fn follow_asset_repository_list(&mut self) {
        let opened: OpenedWorktrees = self.host.session.workspace.app_worktrees.clone();
        if let Ok(reading) = self.asset_repository_list.receiver.try_recv() {
            self.asset_repository_list.reading = false;
            self.adopt_app_heads_reading(reading, &opened);
        }
        let follow = &mut self.asset_repository_list;
        if follow.reading
            || !follow.dirty
            || opened.is_empty()
            || self.host.session.runner.is_none()
            || seeddesk_core::clock::behaviour() < follow.next_reading
        {
            return;
        }
        follow.next_reading = seeddesk_core::clock::behaviour() + super::WORKSPACE_REFRESH_INTERVAL;
        let sender = follow.sender.clone();
        let started = thread::Builder::new()
            .name("mutator-app-heads".to_owned())
            .spawn(move || {
                let heads = read_heads(&opened);
                let _ = sender.send(AppHeadsReading {
                    worktrees: opened,
                    heads,
                });
            });
        match started {
            Ok(_) => {
                follow.reading = true;
                follow.dirty = false;
            }
            Err(error) => {
                self.asset_repository_list.dirty = true;
                let _ = diagnostic_line(format!(
                    "mutator_app_heads_reading_unstarted chat={} error={:?}\n",
                    self.host.session.workspace.identity,
                    format!("{error:#}")
                ));
            }
        }
    }

    fn adopt_app_heads_reading(&mut self, reading: AppHeadsReading, opened: &OpenedWorktrees) {
        // A worktree that opened while the thread read is the next reading's;
        // the opening wrote the list itself.
        if reading.worktrees != *opened {
            return;
        }
        let heads = match reading.heads {
            Ok(heads) => heads,
            Err(error) => {
                self.asset_repository_list.dirty = true;
                let _ = diagnostic_line(format!(
                    "mutator_app_heads_unread chat={} error={:?}\n",
                    self.host.session.workspace.identity,
                    format!("{error:#}")
                ));
                return;
            }
        };
        if self.asset_repository_list.written_for.as_ref() == Some(&heads) {
            return;
        }
        match self
            .host
            .session
            .workspace
            .write_asset_repository_host_input()
        {
            Ok(_) => self.asset_repository_list.written_for = Some(heads),
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_asset_repository_input_unwritten chat={} error={:?}\n",
                    self.host.session.workspace.identity,
                    format!("{error:#}")
                ));
                self.asset_repository_list.dirty = true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::{AgentGitFixture, WorktreeMarkerGuard};

    #[test]
    fn read_heads_reads_through_strict_git_and_refuses_replaced_pointer_without_marker() {
        let fixture = AgentGitFixture::new();
        let app = AppWorktree {
            repository: "our-apps".to_owned(),
            path: fixture.worktree.clone(),
            clone: fixture.root.join("repository"),
            private_git_directory: fixture.tree().private_path().to_path_buf(),
            base_branch: "main".to_owned(),
            base_oid: fixture.head.clone(),
        };

        // Shape 1: staged nested repository with fsmonitor/filter markers.
        assert_eq!(
            read_heads(&vec![app.clone()]).unwrap(),
            vec![("our-apps".to_owned(), Some(fixture.head.clone()))]
        );
        fixture.assert_no_marker("read_heads with staged nested repo");

        // Shape 2: replaced .git pointer gives an error reading and starts no marker.
        let guard = WorktreeMarkerGuard::new();
        let rogue = guard.make_rogue_repo("rogue-read-heads");
        guard.replace_pointer(&fixture.worktree, &rogue);
        assert!(read_heads(&vec![app]).is_err());
        guard.assert_no_marker("read_heads with replaced .git");
        fixture.assert_no_marker("read_heads fixture with replaced .git");
    }
}
