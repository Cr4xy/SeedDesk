//! Watch and report worktree branch departures at host startup and turn-end observation because
//! gates/offers measure the chat's recorded branch and only namespace branches start after restart.
//! A standing departure is reported once; a new departure or return-then-departure is reported
//! again.

use super::provider::HostProviderRecoveryRetry;
use super::ChatHostRuntime;
use crate::host::wake::WakeCause;
use crate::{diagnostic_line, CheckoutDeparture, TranscriptRecord};
use sha2::{Digest, Sha256};

/// The transcript item of the message an agent is handed about a departure,
/// before a digest of what it reports.
pub const CHECKOUT_WARNING_ITEM_PREFIX: &str = "checkout-departure:";

#[derive(Debug, Default)]
pub struct CheckoutWatch {
    /// The departures last reported, by [`CheckoutDeparture::key`]. Empty
    /// while every worktree stands on the chat's branch.
    reported: Vec<String>,
    /// The message the agent has still to be handed: its item and text.
    pending: Option<(String, String)>,
    retry: HostProviderRecoveryRetry,
    /// What the host found while taking the chat up, reported once the
    /// host runs.
    startup: Vec<CheckoutDeparture>,
}

impl CheckoutWatch {
    pub fn starting_with(startup: Vec<CheckoutDeparture>) -> Self {
        Self {
            startup,
            ..Self::default()
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn pending(&self) -> Option<&(String, String)> {
        self.pending.as_ref()
    }
}

fn warning_text(departures: &[CheckoutDeparture]) -> String {
    departures
        .iter()
        .map(CheckoutDeparture::sentence)
        .collect::<Vec<_>>()
        .join("\n\n")
}

impl ChatHostRuntime {
    pub(in crate::host::runtime) fn note_startup_checkout_departures(&mut self) {
        let startup = std::mem::take(&mut self.checkout_watch.startup);
        self.note_checkout_departures(&startup);
    }

    /// Update checkout departure state from startup or a workspace observation, reporting newly
    /// seen departures.
    /// Returning to the chat's branch clears reported state and withdraws any undelivered warning.
    pub(in crate::host::runtime) fn note_checkout_departures(
        &mut self,
        departures: &[CheckoutDeparture],
    ) -> bool {
        let keys = departures
            .iter()
            .map(CheckoutDeparture::key)
            .collect::<Vec<_>>();
        if keys == self.checkout_watch.reported {
            return false;
        }
        self.checkout_watch.reported = keys;
        self.checkout_watch.retry.reset();
        // Only a worktree Mutator put back stands on the chat's branch now;
        // the rest still need the agent.
        let standing = departures
            .iter()
            .filter(|departure| !departure.returned)
            .cloned()
            .collect::<Vec<_>>();
        if departures.is_empty() {
            self.checkout_watch.pending = None;
            return false;
        }
        let text = warning_text(departures);
        let item = format!(
            "{CHECKOUT_WARNING_ITEM_PREFIX}{}",
            &seeddesk_core::digest::hex(Sha256::digest(
                self.checkout_watch.reported.join("\n").as_bytes()
            ))[..16]
        );
        // A departure needs the reader's attention, in the failure band; a
        // worktree Mutator put back is only news.
        let at_unix_ms = Some(crate::now_unix_ms());
        self.core.apply_and_record(if standing.is_empty() {
            TranscriptRecord::System {
                text: text.clone(),
                at_unix_ms,
            }
        } else {
            TranscriptRecord::Failure {
                text: text.clone(),
                at_unix_ms,
            }
        });
        let _ = diagnostic_line(format!(
            "mutator_checkout_departure_noted chat={} departures={} returned={}\n",
            self.host.session.workspace.identity,
            departures.len(),
            departures.len() - standing.len()
        ));
        self.checkout_watch.pending = Some((item, text));
        self.revision = self.revision.wrapping_add(1).max(1);
        true
    }

    /// Deliver a queued departure warning only when the agent is idle and unobstructed: never wake
    /// a parked agent (post-wake turn observation re-detects it) or interrupt an active, stopped,
    /// or user-judged agent.
    pub fn poll_checkout_warning(&mut self) {
        let Some((item, text)) = self.checkout_watch.pending.clone() else {
            return;
        };
        if self.provider_parked()
            || crate::agent_is_working(
                &self.core.status,
                self.core.background_tasks,
                self.core.live_subordinate_agents,
            )
            || !crate::usage_limit_automatic_retry_allowed(
                self.merge_indicator_observed,
                self.merge_indicator,
                self.previewing_own_commit(),
            )
        {
            return;
        }
        let now = seeddesk_core::clock::behaviour();
        if !self.checkout_watch.retry.ready(now) {
            return;
        }
        match self.hand_own_agent(WakeCause::CheckoutWarning, &item, &text) {
            Ok(()) => {
                self.checkout_watch.pending = None;
                self.checkout_watch.retry.reset();
                let _ = diagnostic_line(format!(
                    "mutator_checkout_warning_handed chat={}\n",
                    self.host.session.workspace.identity
                ));
            }
            Err(error) => {
                self.checkout_watch.retry.failed(now);
                let _ = diagnostic_line(format!(
                    "mutator_checkout_warning_deferred chat={} reason={}\n",
                    self.host.session.workspace.identity,
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::scheduling_tests::HeldCompletions;
    use super::super::WorkspaceObservationResult;
    use super::*;
    use crate::host::runtime::test_support::*;
    use crate::tests_prelude::*;

    /// A chat whose agent has had a turn and is at rest, with nothing about
    /// its merge stage holding automatic messages back.
    #[track_caller]
    fn opened_runtime(id: u64) -> (tempfile::TempDir, ChatHostRuntime) {
        let (mut rig, _clock) = HostTestRig::single_clocked_socket(id, &format!("i-{id}.sock"));
        assert!(rig.runtime.core.apply_and_record(TranscriptRecord::User {
            item: None,
            text: "Implement the chat's work.".to_owned(),
            at_unix_ms: None,
        }));
        rig.runtime.core.has_agent_input_ever = true;
        rig.runtime.core.status = crate::ChatStatus::Ready;
        rig.runtime.host.session.retains_dormant_build = false;
        rig.runtime.merge_indicator_observed = true;
        (rig.temporary, rig.runtime)
    }

    fn side_branch_with_a_commit(runtime: &ChatHostRuntime, name: &str) -> String {
        let workspace = &runtime.host.session.workspace;
        let side = format!("mutator/{}/{name}", workspace.identity);
        run_git(&workspace.path, &["checkout", "-q", "-b", &side]);
        seeddesk_atomic_file::write(workspace.path.join("side.txt"), "side\n").unwrap();
        run_git(&workspace.path, &["add", "side.txt"]);
        run_git(&workspace.path, &["commit", "-q", "-m", "Side work."]);
        side
    }

    fn failures(runtime: &ChatHostRuntime) -> Vec<String> {
        runtime
            .core
            .messages
            .iter()
            .filter(|message| message.speaker == crate::Speaker::Failure)
            .map(|message| message.text.clone())
            .collect()
    }

    fn queued_warnings(runtime: &ChatHostRuntime) -> Vec<String> {
        let store = &runtime.host.session.ownership.store;
        store
            .read_chat_queued(&runtime.own_identity())
            .unwrap()
            .into_iter()
            .filter_map(|record| match record {
                crate::QueuedMessageRecord::Instruction { item, text, .. }
                    if item.starts_with(CHECKOUT_WARNING_ITEM_PREFIX) =>
                {
                    Some(text)
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_chat_taken_up_on_its_own_side_branch_starts_and_is_told_both_branches() {
        let (_temporary, mut runtime) = opened_runtime(2601);
        let side = side_branch_with_a_commit(&runtime, "guard-lift");
        let workspace = runtime.host.session.workspace.clone();

        // What a host does as a restart takes the chat up: the recorded
        // worktree attaches on the chat's own side branch...
        let attached = crate::ChatWorkspace::attach(
            &workspace.canonical_root,
            &workspace.identity,
            &workspace.path,
            &workspace.branch,
            &workspace.base_branch,
            &workspace.base_oid,
        )
        .expect("a worktree on the chat's own side branch starts");
        // ...and stays there, because its commit is ahead of the chat's branch.
        let departures = crate::return_chat_checkouts(&attached).unwrap();
        runtime.checkout_watch = CheckoutWatch::starting_with(departures);
        runtime.note_startup_checkout_departures();

        let failures = failures(&runtime);
        assert_eq!(failures.len(), 1, "{failures:?}");
        assert!(
            failures[0].contains(&format!("is on branch {side}"))
                && failures[0].contains(&format!("not on the chat's branch {}", workspace.branch)),
            "{failures:?}"
        );

        runtime.poll_checkout_warning();
        let warnings = queued_warnings(&runtime);
        assert_eq!(
            warnings,
            [failures[0].clone()],
            "the agent is told in the same words"
        );
        assert!(runtime.provider_queue_recovery_needed);
        assert!(runtime.checkout_watch.pending().is_none());

        // The same standing departure, read again, is not reported twice.
        let again = crate::chat_checkout_departures(&workspace).unwrap();
        assert!(!runtime.note_checkout_departures(&again));
        runtime.poll_checkout_warning();
        assert_eq!(queued_warnings(&runtime).len(), 1);
        assert_eq!(self::failures(&runtime).len(), 1);
    }

    #[test]
    fn a_turn_that_leaves_the_chat_branch_is_reported_as_it_ends_and_blocks_done() {
        let _held = HeldCompletions::new();
        let (_temporary, mut runtime) = opened_runtime(2602);
        let side = side_branch_with_a_commit(&runtime, "experiment");

        // The observation every turn ends with, carrying what its worker
        // reads of where the worktrees stand.
        assert!(runtime.request_workspace_observation(true));
        let pending = runtime.workspace_observation_pending.unwrap();
        let workspace = runtime.host.session.workspace.clone();
        let departures = crate::chat_checkout_departures(&workspace).unwrap();
        runtime
            .workspace_observation_sender
            .send(WorkspaceObservationResult {
                spend_observation: None,
                serial: pending.serial,
                chat_identity: workspace.identity.clone(),
                workspace_path: workspace.path.clone(),
                workspace_epoch: Some(pending.workspace_epoch),
                outcome: Ok(crate::WorkspaceObservation::Local {
                    assessment: Box::new(runtime.host.session.workspace_assessment.clone()),
                    build_input_stamp: runtime.host.session.build_input_stamp.clone(),
                    build_readiness: runtime.host.session.build_readiness,
                    build_state_revision: runtime.host.session.build_state_revision,
                    incoming_merge_forecast: None,
                }),
                settled: true,
                checkout_departures: Some(departures),
            })
            .unwrap();
        assert!(runtime.poll_workspace_observation_result());
        let failures = failures(&runtime);
        assert_eq!(failures.len(), 1, "{failures:?}");
        assert!(failures[0].contains(&side), "{failures:?}");
        runtime.poll_checkout_warning();
        assert_eq!(queued_warnings(&runtime).len(), 1);

        let refusal = runtime.mark_done(true).unwrap_err().to_string();
        assert!(
            refusal.contains("SeedDesk worktree is not on the chat's branch"),
            "{refusal}"
        );

        // Back on the chat's branch, the next look forgets the departure, so a
        // later one is reported afresh.
        run_git(&workspace.path, &["checkout", "-q", &workspace.branch]);
        assert!(!runtime.note_checkout_departures(&[]));
        let departures = crate::chat_checkout_departures(&workspace).unwrap();
        assert!(departures.is_empty(), "{departures:?}");
        run_git(&workspace.path, &["checkout", "-q", &side]);
        let departures = crate::chat_checkout_departures(&workspace).unwrap();
        assert!(runtime.note_checkout_departures(&departures));
        assert_eq!(self::failures(&runtime).len(), 2);
    }

    #[test]
    fn a_parked_agent_is_not_woken_for_the_warning() {
        let (_temporary, mut runtime) = opened_runtime(2603);
        side_branch_with_a_commit(&runtime, "parked");
        let workspace = runtime.host.session.workspace.clone();
        let identity = workspace.identity.clone();
        let mut durable = test_durable_gate_wait("b".repeat(32));
        durable.revision_oid = "c".repeat(40);
        let store = runtime.host.session.ownership.store.clone();
        store.write_gate_wait(&identity, &durable).unwrap();
        runtime
            .suspension
            .set_gate(Some(super::super::gate_wait::GateWait::recovered(durable)))
            .unwrap();
        assert!(runtime.provider_parked());

        let departures = crate::chat_checkout_departures(&workspace).unwrap();
        assert!(runtime.note_checkout_departures(&departures));
        assert_eq!(failures(&runtime).len(), 1, "the person reads it at once");
        runtime.poll_checkout_warning();
        assert!(queued_warnings(&runtime).is_empty());
        assert!(
            runtime.checkout_watch.pending().is_some(),
            "the agent is told once its wait has ended"
        );
    }

    #[test]
    fn a_refused_start_ends_the_focused_command_wait_visibly_once() {
        let mut rig = HostTestRig::single_in_workspace(2604);
        let workspace = rig.runtime.host.session.workspace.clone();
        let identity = rig.identity;
        let store = rig.store;
        let mut durable = test_durable_gate_wait("b".repeat(32));
        durable.revision_oid = crate::test_git::git_head(&workspace.path);
        durable.diagnostic = crate::DiagnosticOperation::new(
            crate::BuildRequestKind::FocusedCommand,
            None,
            None,
            None,
        )
        .map(|diagnostic| crate::DiagnosticOperation {
            command: Some("scripts/cargo.sh test -p seeddesk-mutator".to_owned()),
            ..diagnostic
        });
        store.write_gate_wait(&identity, &durable).unwrap();
        let item = format!("gate-wait:{}", durable.id);
        assert!(rig.runtime.core.apply_and_record(TranscriptRecord::Notice {
            item: item.clone(),
            text: "Agent parked while its focused command runs. Mutator is watching its progress."
                .to_owned(),
            at_unix_ms: None,
        }));
        // SeedDesk restarts: the host goes, and the worktree stands on a
        // branch that is not the chat's.
        drop(rig.runtime);
        run_git(&workspace.path, &["checkout", "-q", "-b", "elsewhere"]);
        let header = crate::open_chat_log(&store.log_path(&identity))
            .unwrap()
            .unwrap()
            .header;

        let refused =
            crate::ChatWorkspace::open_stored_directory(&store, &workspace.canonical_root, &header)
                .unwrap_err();
        let mut recorder = store.open_recorder(&identity).unwrap();
        // A transient refusal keeps the wait: the window starts the chat again.
        let capacity = anyhow::Error::new(crate::ChatStartupRefusalReason::Capacity);
        super::super::state::end_waits_for_refused_start(
            &store,
            &mut recorder,
            &identity,
            &capacity,
        );
        assert_eq!(
            store.read_gate_wait(&identity).unwrap().unwrap().outcome,
            None
        );

        super::super::state::end_waits_for_refused_start(
            &store,
            &mut recorder,
            &identity,
            &refused,
        );
        let ended = store.read_gate_wait(&identity).unwrap().unwrap();
        let outcome = ended.outcome.expect("the wait holds how it ended");
        assert!(
            outcome.starts_with("Your focused command ended without a result")
                && outcome.contains("the chat's checkout moved"),
            "{outcome}"
        );
        let log = crate::open_chat_log(&store.log_path(&identity))
            .unwrap()
            .unwrap();
        let notice = log
            .messages
            .iter()
            .find(|message| message.item_id.as_deref() == Some(item.as_str()))
            .unwrap();
        assert!(
            notice
                .text
                .starts_with("The focused command this agent was parked on ended without a result"),
            "the parked notice no longer says it is watching: {}",
            notice.text
        );
        let ended_lines = |log: &crate::LoadedChatLog| {
            log.messages
                .iter()
                .filter(|message| {
                    message.speaker == crate::Speaker::Failure
                        && message
                            .text
                            .starts_with(super::super::gate_wait::PARKED_WAIT_ENDED_PREFIX)
                })
                .count()
        };
        assert_eq!(ended_lines(&log), 1);

        // The window may ask again; a refusal that repeats writes nothing more.
        super::super::state::end_waits_for_refused_start(
            &store,
            &mut recorder,
            &identity,
            &refused,
        );
        let log = crate::open_chat_log(&store.log_path(&identity))
            .unwrap()
            .unwrap();
        assert_eq!(ended_lines(&log), 1);
    }
}
