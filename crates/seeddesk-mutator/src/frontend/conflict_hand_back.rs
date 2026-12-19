//! Hands a conflicted proposal's resolution back to the Merge Manager only after the chat's own
//! gate accepts the exact clean revision and the agent is at rest.
//! Prevents the manager from gating concurrently or failing its batch and starting a duplicate
//! repair while the chat is still fixing it.

use super::merge_repair::{chat_is_at_rest, MERGE_REPAIR_STEP_HOLD};
use super::*;
use seeddesk_workflow::merge_manager_protocol::RepositoryCommit;

/// How long a revision the manager did not take — it never reached the
/// manager, or the manager refused it — waits before it is handed back
/// again.
pub(crate) const CONFLICT_HAND_BACK_HOLD: Duration = MERGE_REPAIR_STEP_HOLD;

/// What the chat carrying a delegated conflict is doing, as this window last
/// heard it from its host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ConflictChatView {
    pub(crate) host_running: bool,
    pub(crate) at_rest: bool,
    /// The chat's own gate accepted the exact revision below.
    pub(crate) build_ready: bool,
    pub(crate) dirty: bool,
    pub(crate) head_oid: String,
    /// The commit each of the chat's asset repository worktrees stands on.
    pub(crate) app_heads: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ConflictHandBack {
    pub(crate) proposal_id: String,
    pub(crate) operation_id: String,
    pub(crate) chat_id: String,
    /// The chat's SeedDesk commit, for a proposal with SeedDesk work.
    pub(crate) commit_oid: Option<String>,
    /// The chat's commit in each asset repository the conflict reaches.
    pub(crate) repositories: Vec<RepositoryCommit>,
}

/// Returns None if the host is down, busy, dirty, unaccepted by the chat's gate on the exact HEAD,
/// missing a worktree reached by the conflict, or still at the proposal's original revision.
pub(crate) fn conflict_hand_back(
    conflict: &ProposalConflictDispatch,
    chat: &ConflictChatView,
) -> Option<ConflictHandBack> {
    if !chat.host_running
        || !chat.at_rest
        || !chat.build_ready
        || chat.dirty
        || chat.head_oid.is_empty()
    {
        return None;
    }
    let mut moved = conflict.changes_seeddesk && chat.head_oid != conflict.proposal_oid;
    let mut repositories = Vec::with_capacity(conflict.repositories.len());
    for delegated in &conflict.repositories {
        let (_, head) = chat
            .app_heads
            .iter()
            .find(|(name, _)| *name == delegated.name)?;
        moved |= *head != delegated.proposal_oid;
        repositories.push(RepositoryCommit {
            name: delegated.name.clone(),
            oid: head.clone(),
        });
    }
    moved.then(|| ConflictHandBack {
        proposal_id: conflict.proposal_id.clone(),
        operation_id: conflict.operation_id.clone(),
        chat_id: conflict.chat_id.clone(),
        commit_oid: conflict.changes_seeddesk.then(|| chat.head_oid.clone()),
        repositories,
    })
}

#[derive(Debug)]
pub(crate) enum HandBackOutcome {
    Sent(Receiver<Result<String>>),
    /// The manager answered it: taken back, handed to the chat again with a
    /// reason, or stopped. The same revision is never handed back again for
    /// the same delegation; the manager has said all it will about it.
    Answered,
    /// The manager did not take it; the same revision may go again from then.
    RetryFrom(Instant),
}

/// In-memory hand-back tracking keyed by operation ID; intentionally non-durable because a
/// restarted window re-sends and the manager handles duplicate/already-answered revisions
/// idempotently.
#[derive(Debug, Default)]
pub(crate) struct ConflictHandBackDriver {
    handed: BTreeMap<String, (ConflictHandBack, HandBackOutcome)>,
}

impl ConflictHandBackDriver {
    /// Forget every delegation the manager no longer names. A hand-back
    /// still on its way is simply not listened to any more.
    pub(crate) fn retain(&mut self, conflicts: &[ProposalConflictDispatch]) {
        self.handed.retain(|operation_id, _| {
            conflicts
                .iter()
                .any(|conflict| conflict.operation_id == *operation_id)
        });
    }

    pub(crate) fn receive(&mut self, now: Instant) -> Vec<(ConflictHandBack, Result<String>)> {
        self.take_answers(now, |receiver| match receiver.try_recv() {
            Ok(answer) => Some(answer),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(anyhow::anyhow!(
                "the hand-back ended without an answer from the merge manager"
            ))),
        })
    }

    /// [`Self::receive`], waiting for every hand-back on its way to be
    /// answered, so a test never has to guess how long that takes.
    #[cfg(test)]
    pub(crate) fn settle_answers(
        &mut self,
        now: Instant,
    ) -> Vec<(ConflictHandBack, Result<String>)> {
        self.take_answers(now, |receiver| {
            Some(receiver.recv().unwrap_or_else(|_| {
                Err(anyhow::anyhow!(
                    "the hand-back ended without an answer from the merge manager"
                ))
            }))
        })
    }

    fn take_answers(
        &mut self,
        now: Instant,
        mut answer_of: impl FnMut(&Receiver<Result<String>>) -> Option<Result<String>>,
    ) -> Vec<(ConflictHandBack, Result<String>)> {
        let mut answers = Vec::new();
        for (hand_back, outcome) in self.handed.values_mut() {
            let HandBackOutcome::Sent(receiver) = outcome else {
                continue;
            };
            let Some(answer) = answer_of(receiver) else {
                continue;
            };
            *outcome = if answer.is_ok() {
                HandBackOutcome::Answered
            } else {
                HandBackOutcome::RetryFrom(now + CONFLICT_HAND_BACK_HOLD)
            };
            answers.push((hand_back.clone(), answer));
        }
        answers
    }

    /// Whether `hand_back` goes to the manager now: nothing of its
    /// delegation is on its way, and it is a revision the manager has not
    /// answered or one it refused long enough ago.
    pub(crate) fn due(&self, hand_back: &ConflictHandBack, now: Instant) -> bool {
        match self.handed.get(&hand_back.operation_id) {
            None => true,
            Some((_, HandBackOutcome::Sent(_))) => false,
            Some((last, HandBackOutcome::Answered)) => last != hand_back,
            Some((last, HandBackOutcome::RetryFrom(from))) => last != hand_back || now >= *from,
        }
    }

    pub(crate) fn sent(&mut self, hand_back: ConflictHandBack, outcome: HandBackOutcome) {
        self.handed
            .insert(hand_back.operation_id.clone(), (hand_back, outcome));
    }

    pub(crate) fn is_ready(&self) -> bool {
        self.handed.values().any(|(_, outcome)| {
            matches!(outcome, HandBackOutcome::Sent(receiver) if receiver.is_ready())
        })
    }

    pub(crate) fn is_ready_or_due(&self, now: Instant) -> bool {
        self.handed.values().any(|(_, outcome)| match outcome {
            HandBackOutcome::Sent(receiver) => receiver.is_ready(),
            HandBackOutcome::RetryFrom(from) => now >= *from,
            HandBackOutcome::Answered => false,
        })
    }

    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.handed
            .values()
            .filter_map(|(_, outcome)| match outcome {
                HandBackOutcome::RetryFrom(from) => Some(*from),
                HandBackOutcome::Sent(_) | HandBackOutcome::Answered => None,
            })
            .min()
    }
}

impl Mutator {
    /// Only the window running the Merge Manager hands back resolved conflicts (auxiliary windows
    /// would race it), and only after this window delivered the current/renewed delegation to the
    /// chat.
    pub(super) fn hand_back_resolved_conflicts(&mut self, conflicts: &[ProposalConflictDispatch]) {
        let Some(socket_path) = self.merge_manager.socket_path.clone() else {
            return;
        };
        let now = seeddesk_core::clock::behaviour();
        self.conflict_hand_back_driver.retain(conflicts);
        for (hand_back, answer) in self.conflict_hand_back_driver.receive(now) {
            let (event, detail) = match &answer {
                Ok(message) => ("mutator_conflict_hand_back_answered", message.clone()),
                Err(error) => ("mutator_conflict_hand_back_refused", format!("{error:#}")),
            };
            let _ = diagnostic_line(format!(
                "{event} proposal={} operation={} head={} detail={}\n",
                hand_back.proposal_id,
                hand_back.operation_id,
                hand_back.commit_oid.as_deref().unwrap_or("-"),
                serde_json::to_string(&detail).unwrap_or_default()
            ));
        }
        for conflict in conflicts {
            if !self
                .dispatched_proposal_conflicts
                .contains_key(&conflict.operation_id)
            {
                continue;
            }
            let Some(identity) = chat_identity_in_proposal(&conflict.chat_id) else {
                continue;
            };
            let Some(entry) = self.chats.by_identity(identity) else {
                continue;
            };
            let view = ConflictChatView {
                host_running: entry.shared.host.is_some(),
                at_rest: chat_is_at_rest(entry),
                build_ready: entry.shared.build_ready,
                dirty: entry.shared.workspace_dirty,
                head_oid: entry.shared.workspace_head_oid.clone(),
                app_heads: entry.shared.workspace_app_heads.clone(),
            };
            let Some(hand_back) = conflict_hand_back(conflict, &view) else {
                continue;
            };
            if !self.conflict_hand_back_driver.due(&hand_back, now) {
                continue;
            }
            let _ = diagnostic_line(format!(
                "mutator_conflict_hand_back chat={identity} proposal={} operation={} head={}\n",
                hand_back.proposal_id,
                hand_back.operation_id,
                hand_back.commit_oid.as_deref().unwrap_or("-"),
            ));
            let (sender, receiver) = mpsc::sync_channel(1);
            let socket_path = socket_path.clone();
            let request = hand_back.clone();
            let spawned = thread::Builder::new()
                .name("mutator-conflict-hand-back".to_owned())
                .spawn(move || {
                    let _ = sender.send(crate::hand_back_conflict_resolution(
                        &socket_path,
                        &request.proposal_id,
                        &request.operation_id,
                        &request.chat_id,
                        request.commit_oid.as_deref(),
                        request.repositories,
                    ));
                });
            let outcome = match spawned {
                Ok(_) => HandBackOutcome::Sent(receiver),
                Err(_) => HandBackOutcome::RetryFrom(now + CONFLICT_HAND_BACK_HOLD),
            };
            self.conflict_hand_back_driver.sent(hand_back, outcome);
        }
    }
}
