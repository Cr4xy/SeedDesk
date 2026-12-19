//! Terminal --start requests (accepted only once a chat's model is settled) are recorded before
//! discovery and spent before starting so no two windows or restarts start one chat twice; a failed
//! start leaves the chat waiting rather than spawning a second agent.

use super::*;

#[derive(Default)]
pub(crate) struct TerminalStartFollower {
    /// Chats whose request this window has read, or is reading, so each is
    /// read once rather than on every pass.
    looked_at: BTreeSet<String>,
    /// Chats whose request this window spent and has not started yet.
    owed: BTreeSet<String>,
    retry_at: BTreeMap<String, Instant>,
}

impl TerminalStartFollower {
    pub(super) fn deadline(&self) -> Option<Instant> {
        let now = seeddesk_core::clock::behaviour();
        self.retry_at.values().copied().filter(|at| *at > now).min()
    }
}

const TERMINAL_START_RETRY: Duration = Duration::from_millis(250);

impl Mutator {
    pub(crate) fn follow_terminal_starts(&mut self) {
        if !self.settings.terminal_chats_start_mutator_chats {
            return;
        }
        let now = seeddesk_core::clock::behaviour();
        let mut reads = Vec::new();
        let mut starts = Vec::new();
        for (_, entry) in self.chats.maintenance_entries() {
            let identity = entry.identity();
            let startable = !entry.chat.archived
                && !entry.chat.deleting
                && !entry.chat.prepared.is_empty()
                && !entry.chat.has_agent_input_ever
                && !entry.awaits_trusted_decision()
                && !matches!(
                    entry.shared.liveness,
                    SharedLiveness::PreparedChatPending { .. }
                )
                && entry.shared.pending_submission.is_none()
                && self
                    .terminal_start_follower
                    .retry_at
                    .get(identity)
                    .is_none_or(|at| now >= *at);
            if !startable {
                continue;
            }
            if self.terminal_start_follower.owed.contains(identity) {
                starts.push(identity.to_owned());
            } else if !self.terminal_start_follower.looked_at.contains(identity) {
                reads.push(identity.to_owned());
            }
        }
        for identity in reads {
            self.take_terminal_start(identity);
        }
        for identity in starts {
            self.start_terminal_chat(&identity);
        }
    }

    /// Spend `identity`'s start request, if it has one and the person's
    /// choice still stands in the settings every window shares.
    fn take_terminal_start(&mut self, identity: String) {
        let key = format!("terminal-start:{identity}");
        if self.workers.filesystem.pending(&key) {
            return;
        }
        self.terminal_start_follower
            .looked_at
            .insert(identity.clone());
        let store = self.chat_store.clone();
        let settings = self.settings_store.clone();
        let target = identity.clone();
        let retry_identity = identity.clone();
        let queued = self.filesystem(
            key,
            crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Starting a chat a terminal asked for…",
            ),
            move || -> Result<bool> {
                if !settings.load()?.terminal_chats_start_mutator_chats {
                    return Ok(false);
                }
                store.take_chat_command_line_start(&target)
            },
            move |window, result| match result {
                Ok(false) => {}
                Ok(true) => {
                    let _ = diagnostic_line(format!(
                        "mutator_terminal_chat_start_taken chat={identity}\n"
                    ));
                    window.terminal_start_follower.owed.insert(identity.clone());
                    window.start_terminal_chat(&identity);
                }
                Err(error) => window.retry_terminal_start(&identity, &error),
            },
        );
        if let Err(error) = queued {
            self.retry_terminal_start(&retry_identity, &error);
        }
    }

    fn start_terminal_chat(&mut self, identity: &str) {
        let Some(index) = self.chats.index_of(identity) else {
            return;
        };
        match self.start_prepared_conversation(index) {
            super::children::PreparedStartAdmission::Deferred => {
                self.terminal_start_follower.retry_at.insert(
                    identity.to_owned(),
                    seeddesk_core::clock::behaviour() + TERMINAL_START_RETRY,
                );
            }
            outcome => {
                self.terminal_start_follower.owed.remove(identity);
                self.terminal_start_follower.retry_at.remove(identity);
                let _ = diagnostic_line(format!(
                    "mutator_terminal_chat_started chat={identity} admitted={}\n",
                    outcome == super::children::PreparedStartAdmission::Admitted
                ));
            }
        }
    }

    /// Read `identity`'s request again later: reading or spending it failed,
    /// so whether it stands is still unknown.
    fn retry_terminal_start(&mut self, identity: &str, error: &anyhow::Error) {
        self.terminal_start_follower.looked_at.remove(identity);
        self.terminal_start_follower.retry_at.insert(
            identity.to_owned(),
            seeddesk_core::clock::behaviour() + TERMINAL_START_RETRY,
        );
        let _ = diagnostic_line(format!(
            "mutator_terminal_chat_start_deferred chat={identity} reason={}\n",
            serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
        ));
    }
}
